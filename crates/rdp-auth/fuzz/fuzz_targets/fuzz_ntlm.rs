//! NTLM message parsing — Negotiate, Challenge, Authenticate
//! (MS-NLMP §2.2, AGENT_BRIEF D11).
//!
//! These decoders run before any authentication decision, on bytes from a
//! server that may be hostile: variable-length AV pairs, offsets that point
//! outside the message, and version fields whose length the header lies
//! about. The contract under test: no input panics, every failure is an
//! `AuthError`, and no field is read past the buffer.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rdp_auth::ntlm::messages::{decode_authenticate, decode_challenge, decode_negotiate};

fuzz_target!(|data: &[u8]| {
    let _ = decode_negotiate(data);
    let _ = decode_challenge(data);
    let _ = decode_authenticate(data);
});
