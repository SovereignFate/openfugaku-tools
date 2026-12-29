//! Throwaway: read the XP5 SoC sensor/peripheral pages on the live
//! service-mode camera to answer "can we see temperature / chip temp / voltage".
//!
//! The catalog locates three 4 KiB blocks on xm5-130 (catalog/soc/xp5/blocks):
//!   temperature  0xFF90_5000  "SoC temperature conversion page"
//!   adc          0xFF90_6000  "ADC with run-supplied key samples"
//!   sensor       0xFF90_E000  "sensor command window"
//! These are MMIO, above the 0xF0000000 flash window that wedges on direct
//! reads, so they are expected to be safe — but we still probe 16 bytes first
//! and only pull the full page once the probe answers, so a bad address cannot
//! take the whole session down with it.
//!
//! Read-mostly: the only write is the RAM debug byte (cleared on restart, never
//! touches internal flash). Closes the session on every path.
use fujimod_usb::{
    connection::{self, Connection, DeviceFilter, TransferOptions},
    ff80::commands::{
        configuration::ConfigurationView,
        memory::{Address, DebugMemoryLimits, MemoryRange},
    },
    operations::{configuration, memory},
};
use std::{num::NonZeroU32, time::Duration};

const GUARD_OFFSET: u32 = 163; // 0xa3
const DEBUG_OFFSET: u32 = 247; // 0xf7

const TEMPERATURE_BASE: u32 = 0xFF90_5000;
const ADC_BASE: u32 = 0xFF90_6000;
const SENSOR_BASE: u32 = 0xFF90_E000;
const PAGE: u32 = 4096;

fn main() {
    if let Err(error) = futures_lite::future::block_on(run()) {
        eprintln!("error: {error:?}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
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
        return Err("no interface".into());
    };
    let conn = Connection::open(
        device,
        *interface,
        TransferOptions {
            timeout: Duration::from_secs(30),
            max_reply_bytes: NonZeroU32::new(1 << 20).unwrap(),
        },
    )
    .await?;
    let mut session = conn.begin_session(None).await?;
    eprintln!("session begun");

    let config_limit = NonZeroU32::new(256).unwrap();
    let mem_limits = DebugMemoryLimits {
        read: NonZeroU32::new(256).unwrap(),
        write: NonZeroU32::new(256).unwrap(),
    };

    let result: Result<(), Box<dyn std::error::Error>> = async {
        // 1. reset guard + debug byte, arm the debug byte if it is 0.
        let guard = configuration::read_byte(
            &mut session,
            ConfigurationView::Ram,
            GUARD_OFFSET,
            config_limit,
        )
        .await?;
        eprintln!("guard byte [Ram {GUARD_OFFSET}] = {guard}");
        let before = configuration::read_byte(
            &mut session,
            ConfigurationView::Ram,
            DEBUG_OFFSET,
            config_limit,
        )
        .await?;
        eprintln!("debug byte [Ram {DEBUG_OFFSET}] before = {before}");
        if before == 0 {
            configuration::write_byte_verified(
                &mut session,
                ConfigurationView::Ram,
                DEBUG_OFFSET,
                1,
                config_limit,
            )
            .await?;
            eprintln!("debug byte armed -> 1");
        } else {
            eprintln!("debug byte already {before}; not arming");
        }

        // 2. staged 16-byte probes of each page base.
        let probes: [(&str, u32); 3] = [
            ("temperature 0xFF905000", TEMPERATURE_BASE),
            ("adc         0xFF906000", ADC_BASE),
            ("sensor      0xFF90E000", SENSOR_BASE),
        ];
        let mut serviceable: Vec<(&str, u32)> = Vec::new();
        for (label, base) in probes {
            let range =
                MemoryRange::new(Address(base), NonZeroU32::new(16).unwrap()).expect("range");
            match memory::read_range(&mut session, range, mem_limits).await {
                Ok(bytes) => {
                    let preview: Vec<String> =
                        bytes.iter().map(|b| format!("{b:02x}")).collect();
                    eprintln!("PROBE OK   {label}: [{}]", preview.join(" "));
                    serviceable.push((label, base));
                }
                Err(error) => eprintln!("PROBE FAIL  {label}: {error:?}"),
            }
        }

        // 3. full 4 KiB pages for whichever probed OK.
        for (label, base) in &serviceable {
            let range =
                MemoryRange::new(Address(*base), NonZeroU32::new(PAGE).unwrap()).expect("range");
            match memory::read_range(&mut session, range, mem_limits).await {
                Ok(bytes) => {
                    let nonzero = bytes.iter().filter(|b| **b != 0).count();
                    let preview: Vec<String> =
                        bytes.iter().take(32).map(|b| format!("{b:02x}")).collect();
                    eprintln!(
                        "PAGE OK     {label}: {} bytes, {nonzero} nonzero, first 32: [{}]",
                        bytes.len(),
                        preview.join(" ")
                    );
                    // Persist for offline analysis.
                    let name = if label.contains("temperature") {
                        "xm5-temperature-page.bin"
                    } else if label.contains("adc") {
                        "xm5-adc-page.bin"
                    } else {
                        "xm5-sensor-page.bin"
                    };
                    let path = format!("/tmp/opencode/{name}");
                    match std::fs::write(&path, &bytes) {
                        Ok(_) => eprintln!("          wrote {path}"),
                        Err(error) => eprintln!("          write {path} failed: {error}"),
                    }
                }
                Err(error) => eprintln!("PAGE FAIL   {label}: {error:?}"),
            }
        }

        Ok(())
    }
    .await;

    match session.close().await {
        Ok(_) => eprintln!("session closed"),
        Err(error) => eprintln!("session close failed: {error:?}"),
    }
    result
}