//! Throwaway: test the debug-gate hypothesis.
//!
//! The flash path (flash/xp5.rs) arms the debug byte via
//! ConfigurationView::Ram[debug_offset] (0 -> 1) BEFORE doing 0x200001 memory
//! reads, and requires the reset guard byte to already be 1. The state::dump
//! path (bulk.rs) never touches ConfigurationView::Ram at all.
//!
//! Hypothesis: the 0x200001 memory reads are failing because the debug byte
//! was never armed on this session. This probe:
//!   1. reads the guard byte (offset 163 / 0xa3) and reports it
//!   2. reads the debug byte (offset 247 / 0xf7) and reports it
//!   3. if debug == 0, arms it to 1 (RAM-only, reversible) and reports
//!   4. retries a 0x200001 memory read and reports whether it now works
//!
//! Read-mostly: the only write is the RAM debug byte, which is cleared on
//! restart and never touches internal flash. Closes the session on every path.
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

    // A small in-window DRAM read to test with.
    let probe =
        MemoryRange::new(Address(0x0000_4000), NonZeroU32::new(16).unwrap()).expect("valid range");

    let result: Result<(), Box<dyn std::error::Error>> = async {
        // 1. reset guard byte
        match configuration::read_byte(
            &mut session,
            ConfigurationView::Ram,
            GUARD_OFFSET,
            config_limit,
        )
        .await
        {
            Ok(value) => eprintln!("guard byte [Ram {GUARD_OFFSET}] = {value}"),
            Err(error) => eprintln!("guard byte read FAILED: {error:?}"),
        }

        // 2. debug byte, before arming
        let before = configuration::read_byte(
            &mut session,
            ConfigurationView::Ram,
            DEBUG_OFFSET,
            config_limit,
        )
        .await?;
        eprintln!("debug byte [Ram {DEBUG_OFFSET}] before = {before}");

        // 3. baseline memory read (should fail if the hypothesis holds)
        match memory::read_range(&mut session, probe, mem_limits).await {
            Ok(bytes) => eprintln!("baseline memory read OK: {} bytes", bytes.len()),
            Err(error) => eprintln!("baseline memory read FAIL: {error:?}"),
        }

        // 4. arm the debug byte if it is 0 (RAM-only, reversible)
        if before == 0 {
            configuration::write_byte_verified(
                &mut session,
                ConfigurationView::Ram,
                DEBUG_OFFSET,
                1,
                config_limit,
            )
            .await?;
            let after = configuration::read_byte(
                &mut session,
                ConfigurationView::Ram,
                DEBUG_OFFSET,
                config_limit,
            )
            .await?;
            eprintln!("debug byte armed -> {after}");
        } else {
            eprintln!("debug byte already {before}; not arming");
        }

        // 5. retry the memory read after arming
        match memory::read_range(&mut session, probe, mem_limits).await {
            Ok(bytes) => {
                let preview: Vec<String> = bytes.iter().take(8).map(|b| format!("{b:02x}")).collect();
                eprintln!(
                    "POST-ARM memory read OK: {} bytes [{} ...]",
                    bytes.len(),
                    preview.join(" ")
                );
            }
            Err(error) => eprintln!("POST-ARM memory read FAIL: {error:?}"),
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