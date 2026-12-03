//! Virtual-channel reassembly over hostile fragments
//! (MS-RDPBCGR §2.2.6.1, AGENT_BRIEF D11).
//!
//! The reassemblers are where declared lengths meet real buffers: a Data
//! First declares a total that may never arrive, may be larger than the cap
//! (which must refuse rather than allocate), and may interleave with a
//! second message that starts before the first finished. `Segmented` headers
//! carry their own declared sizes on top.
//!
//! Input shape: a stream of (total_length_hint, payload) pairs taken from the
//! raw bytes, so the fuzzer controls both the fragmentation and the lies.

#![no_main]

use arbitrary::{Arbitrary, Unstructured};
use libfuzzer_sys::fuzz_target;
use rdp_pdu::{Decode, DvcReassembler, Reader, Segmented};

fuzz_target!(|data: &[u8]| {
    let mut u = Unstructured::new(data);
    let mut reasm = DvcReassembler::new();
    // At most 16 fragments per input keeps one execution cheap while still
    // covering interleaving and the never-completing declaration case.
    for _ in 0..16 {
        let Ok(declares) = bool::arbitrary(&mut u) else {
            break;
        };
        let Ok(total) = u32::arbitrary(&mut u) else {
            break;
        };
        let Ok(len16) = u16::arbitrary(&mut u) else {
            break;
        };
        let Ok(payload) = u.bytes(usize::from(len16) % 4096) else {
            break;
        };
        let hint = if declares { Some(total) } else { None };
        let _ = reasm.push(hint, payload);
    }

    // A segmented/compressed header is parsed from the same kind of bytes.
    let mut r = Reader::new(data);
    let _ = Segmented::decode(&mut r);
});
