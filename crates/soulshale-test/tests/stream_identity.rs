//! Stream identity on the real server (#284): every connection's packets with the tick phases
//! on helper threads equal those with one thread, and a run that takes work done ahead for
//! stale blocks is caught ([`soulshale_test::stream_identity`]).

#[test]
#[ignore = "quick tier: cargo xtask parity quick"]
fn stream_identity_16_players() {
    let summary = soulshale_test::stream_identity::check(16).unwrap_or_else(|e| panic!("{e}"));
    println!("{summary}");
}

#[test]
#[ignore = "nightly (scripts/testserver/nightly.sh)"]
fn stream_identity_64_players() {
    let summary = soulshale_test::stream_identity::check(64).unwrap_or_else(|e| panic!("{e}"));
    println!("{summary}");
}
