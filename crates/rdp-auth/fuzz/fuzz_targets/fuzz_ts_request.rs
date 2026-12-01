//! CredSSP TSRequest / TSCredentials DER parsing
//! (MS-CSSP §2.2, AGENT_BRIEF D11).
//!
//! The outermost attacker-controlled structure in the NLA handshake: nested
//! ASN.1 with optional fields whose tags the peer chooses. The credentials
//! payload is decoded from the same bytes because a TSRequest delivers it
//! verbatim inside `authInfo`, and its own field lengths are a second lie
//! surface.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rdp_auth::credssp::ts_credentials::{decode_credentials, decode_password_creds};
use rdp_auth::credssp::ts_request::TsRequest;

fuzz_target!(|data: &[u8]| {
    let _ = TsRequest::decode(data);
    let _ = decode_credentials(data);
    let _ = decode_password_creds(data);
});
