//! Throwaway: probe individual 0x200001 direct memory reads on the live
//! service-mode camera to characterise exactly which addresses (if any) the
//! camera currently services. Read-only; closes the session on every path.
use fujimod_usb::{
    connection::{self, Connection, DeviceFilter, TransferOptions},
    ff80::commands::memory::{Address, DebugMemoryLimits, MemoryRange},
    operations::memory::read_range,
};
use std::{num::NonZeroU32, time::Duration};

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

    let limits = DebugMemoryLimits {
        read: NonZeroU32::new(256).unwrap(),
        write: NonZeroU32::new(256).unwrap(),
    };

    // (label, address, size) — in-window DRAM, mapped probe, code check, and
    // an out-of-window ROM address.
    let tests: [(&str, u32, u32); 9] = [
        ("dram base (window start)", 0x0000_4000, 16),
        ("mapped_probe 0x30ed000", 0x030E_D000, 16),
        ("code_check 0x30eebfc", 0x030E_EBFC, 16),
        ("registered_buffer 0x4410008", 0x0441_0008, 16),
        ("source_state 0x4990030", 0x0499_0030, 16),
        ("boot-rom 0xffc00000 (out)", 0xFFC0_0000, 16),
        ("FLASH window 0xF0000000", 0xF000_0000, 16),
        ("FLASH window +0x1000", 0xF000_1000, 16),
        ("flash driver state 0xEF5C0", 0x000E_F5C0, 16),
    ];

    for (label, address, size) in tests {
        let range =
            MemoryRange::new(Address(address), NonZeroU32::new(size).unwrap()).expect("valid range");
        match read_range(&mut session, range, limits).await {
            Ok(bytes) => {
                let preview: Vec<String> = bytes
                    .iter()
                    .take(8)
                    .map(|b| format!("{b:02x}"))
                    .collect();
                eprintln!("OK   {label}: {} bytes [{} ...]", bytes.len(), preview.join(" "));
            }
            Err(error) => {
                eprintln!("FAIL {label}: {error:?}");
            }
        }
    }

    match session.close().await {
        Ok(_) => eprintln!("session closed"),
        Err(error) => eprintln!("session close failed: {error:?}"),
    }
    Ok(())
}