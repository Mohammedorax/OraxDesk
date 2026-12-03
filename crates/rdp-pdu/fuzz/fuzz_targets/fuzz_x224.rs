//! X.224 connection-request/confirm parsing (MS-RDPBCGR §2.2.1, AGENT_BRIEF
//! D11). The negotiation structures are nested inside these two and come
//! along for the ride.
//!
//! Bytes from a stranger, decoded through the same `Reader` the session uses.
//! The contract under test is the parser's own: no input panics, every
//! failure is a `PduResult` error, and a truncated or wildly sized field is
//! refused rather than read past the buffer.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rdp_pdu::{Decode, Reader, X224ConnectionConfirm, X224ConnectionRequest};

fuzz_target!(|data: &[u8]| {
    let mut r = Reader::new(data);
    let _ = X224ConnectionRequest::decode(&mut r);
    let mut r = Reader::new(data);
    let _ = X224ConnectionConfirm::decode(&mut r);
});
