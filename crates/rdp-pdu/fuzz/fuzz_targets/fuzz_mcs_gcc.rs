//! MCS Connect-Initial/Response and the GCC conference blocks inside them
//! (MS-RDPBCGR §2.2.1.3, AGENT_BRIEF D11).
//!
//! The GCC blocks are the largest attacker-controlled structure in the
//! connection sequence: nested lengths, capability arrays and (in the server
//! certificate path) a whole certificate blob. `parse_server_certificate` is
//! driven on the raw tail as well, because it is reachable from the blocks
//! and has its own length-prefixed formats.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rdp_pdu::{
    parse_server_certificate, ClientGccBlocks, ConferenceCreateRequest, ConferenceCreateResponse,
    ConnectInitial, ConnectResponse, Decode, Reader, ServerGccBlocks,
};

fuzz_target!(|data: &[u8]| {
    let mut r = Reader::new(data);
    let _ = ConnectInitial::decode(&mut r);
    let mut r = Reader::new(data);
    let _ = ConnectResponse::decode(&mut r);
    let mut r = Reader::new(data);
    let _ = ConferenceCreateRequest::decode(&mut r);
    let mut r = Reader::new(data);
    let _ = ConferenceCreateResponse::decode(&mut r);
    let mut r = Reader::new(data);
    let _ = ClientGccBlocks::decode(&mut r);
    let mut r = Reader::new(data);
    let _ = ServerGccBlocks::decode(&mut r);
    let _ = parse_server_certificate(data);
});
