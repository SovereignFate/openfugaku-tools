//! Throwaway probe: enumerate embedded update units, then search for the
//! xp5-cmd-callback profile's offline facts in BOTH decoded units and the
//! whole inverted DAT image (raw regions: header, control block, gaps).
use sha2::{Digest, Sha256};

fn parse32(s: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).expect("hex");
    }
    out
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("usage: scan_units DAT")?;
    let raw = std::fs::read(&path)?;
    let candidates = fujimod_firmware::scan(&raw);
    eprintln!("candidates: {}", candidates.len());
    let want = parse32("8d590103f11bcc2dc4b4f4fca056353bca5a3574e411f37d21fa00fe074c1cef");

    // Search the whole inverted image (covers raw regions between/around units).
    let inv = fujimod_firmware::invert(&raw);
    let mut hits = 0usize;
    for off in 0..=(inv.len() - 16) {
        let d = Sha256::digest(&inv[off..off + 16]);
        if d.as_slice() == &want[..] {
            hits += 1;
            let loc = candidates.iter().enumerate().find_map(|(i, c)| {
                let end = c.offset + c.compression.packed_size as usize;
                if off >= c.offset && off < end {
                    Some(format!("inside unit {i} packed [{:#x},{:#x})", c.offset, end))
                } else {
                    None
                }
            });
            if hits <= 20 {
                println!("RAW-CACHE-SYNC inv_offset {off} ({off:#x}) {}", loc.unwrap_or_else(|| "raw region".into()));
            }
        }
    }
    eprintln!("raw-image cache-sync hits: {hits}");
    Ok(())
}
