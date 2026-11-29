#![no_main]
use libfuzzer_sys::fuzz_target;
use vtorrent_p2p::message::{decode_v2, VersionMsg};

fuzz_target!(|data: &[u8]| {
    // Exercise the daemon's bounded decoder, which is what actually parses
    // untrusted peer payloads. A panic or an unbounded allocation is a finding.
    let _: Option<VersionMsg> = decode_v2(data).ok();
});
