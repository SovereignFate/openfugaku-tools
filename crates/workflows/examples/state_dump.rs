//! Throwaway: capture xm5-130 state regions over the ff80 service interface.
//!
//! usage: state_dump [region-name ...]   (default: all catalog regions)
//! Writes /tmp/opencode/xm5-state-dump/<name>.bin and logs each region sha256.
//!
//! The camera holds ONE ff80 session at a time and only releases it on C4
//! close (or power-cycle), so this example closes the session on every path —
//! a failed run that never closes leaves the camera stuck at "session already
//! open" for the next attempt.
use fujimod_catalog::ReferenceCatalog;
use fujimod_usb::{
    connection::{self, Connection, DeviceFilter, TransferOptions},
    ff80::commands::memory::DebugMemoryLimits,
};
use fujimod_workflows::{
    state::{self, CapturedRegion},
    Limits,
};
use std::{fs, num::NonZeroU32, path::PathBuf, time::Duration};

const CATALOG: &str = "/home/topre/Documents/ml-projects/openfugaku-tools/catalog";
const FIRMWARE: &str = "xm5-130";
const OUTDIR: &str = "/tmp/opencode/xm5-state-dump";

fn main() {
    if let Err(error) = futures_lite::future::block_on(run()) {
        eprintln!("error: {error:?}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let wanted: Vec<String> = std::env::args().skip(1).collect();
    let outdir = PathBuf::from(OUTDIR);
    fs::create_dir_all(&outdir)?;

    let devices = connection::discover(DeviceFilter::Diagnostic).await?;
    let Some(device) = devices.first() else {
        return Err("no service-mode camera (04cb:ff80) found".into());
    };
    eprintln!(
        "device {:04x}:{:04x} bus {}",
        device.vendor_id(),
        device.product_id(),
        device.bus_id()
    );
    let interfaces = connection::interfaces(device).await?;
    let Some(interface) = interfaces.first() else {
        return Err("camera exposed no interface".into());
    };
    let conn = Connection::open(
        device,
        *interface,
        TransferOptions {
            timeout: Duration::from_secs(60),
            max_reply_bytes: NonZeroU32::new(8 << 20).unwrap(),
        },
    )
    .await?;
    let mut session = conn.begin_session(None).await?;
    eprintln!("session begun");

    // Everything after begin_session runs in a block so the session can be
    // closed afterwards on success AND on failure.
    let result: Result<(), Box<dyn std::error::Error>> = async {
        let catalog = ReferenceCatalog::load(CATALOG)?;
        let selected = catalog.resolve_firmware(FIRMWARE)?;
        let Some(bulk) = selected.bulk.clone() else {
            return Err(format!("no bulk facts for {FIRMWARE}").into());
        };
        let Some(mut state) = selected.state.clone() else {
            return Err(format!("no state facts for {FIRMWARE}").into());
        };
        if !wanted.is_empty() {
            state.regions.retain(|region| wanted.iter().any(|name| name == &region.name));
        }
        eprintln!(
            "regions: {:?}",
            state
                .regions
                .iter()
                .map(|region| (&region.name, region.size))
                .collect::<Vec<_>>()
        );
        let bytes = NonZeroU32::new(256).unwrap();
        let limits = Limits {
            memory: DebugMemoryLimits {
                read: bytes,
                write: bytes,
            },
            configuration: bytes,
        }
        .for_firmware(catalog.workflow(FIRMWARE))?;

        // Arm the debug-access byte (RAM-only) before any 0x200001 memory read.
        // The flash path (flash/xp5.rs) latches this byte 0->1 via
        // ConfigurationView::Ram before reading; the state-dump path never did,
        // which is why every direct memory read failed with
        // DeviceStatus { command: 0x200001, primary: 1, secondary: 65535 } until
        // the byte was armed. Offsets are the xp5-family constants
        // (guard 0xa3=163, debug 0xf7=247; see flash/xp5_tests.rs and
        // flash/build.rs). xm5 publishes no service-workflow facts, so
        // catalog.workflow() is None and these cannot be sourced from the
        // ServiceSetup — they are hardcoded here for this throwaway probe.
        // RAM-only: the byte clears on restart, no internal-flash write.
        use fujimod_usb::{
            ff80::commands::configuration::ConfigurationView, operations::configuration,
        };
        const GUARD_OFFSET: u32 = 163; // 0xa3 — xp5 reset-guard byte (RAM)
        const DEBUG_OFFSET: u32 = 247; // 0xf7 — xp5 debug-access byte (RAM)
        let guard = configuration::read_byte(
            &mut session,
            ConfigurationView::Ram,
            GUARD_OFFSET,
            bytes,
        )
        .await?;
        if guard != 1 {
            return Err(format!(
                "reset guard [Ram {GUARD_OFFSET}] = {guard}, expected 1 (camera not in service mode?)"
            )
            .into());
        }
        eprintln!("guard byte [Ram {GUARD_OFFSET}] = {guard}");
        let debug_before = configuration::read_byte(
            &mut session,
            ConfigurationView::Ram,
            DEBUG_OFFSET,
            bytes,
        )
        .await?;
        eprintln!("debug byte [Ram {DEBUG_OFFSET}] before = {debug_before}");
        if debug_before == 0 {
            configuration::write_byte_verified(
                &mut session,
                ConfigurationView::Ram,
                DEBUG_OFFSET,
                1,
                bytes,
            )
            .await?;
            eprintln!("debug byte armed -> 1 (RAM-only, cleared on restart)");
        }

        let mut written = 0usize;
        state::dump(
            &mut session,
            &bulk,
            &state,
            limits,
            &mut |region: CapturedRegion| -> Result<(), String> {
                let path = outdir.join(format!("{}.bin", region.region.name));
                fs::write(&path, &region.data).map_err(|error| error.to_string())?;
                eprintln!(
                    "WROTE {} ({} bytes) sha256={}",
                    path.display(),
                    region.data.len(),
                    region.sha256
                );
                written += 1;
                Ok(())
            },
            &mut |done, total| -> Result<(), String> {
                if done == 0 || done % (64 << 20) == 0 {
                    eprintln!("progress {done}/{total}");
                }
                Ok(())
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
        eprintln!("done: {written} region(s) in {}", outdir.display());
        Ok(())
    }
    .await;

    // Close on every path so the camera never holds a stuck session.
    match session.close().await {
        Ok(_) => eprintln!("session closed"),
        Err(error) => eprintln!("session close failed: {error:?}"),
    }

    result
}