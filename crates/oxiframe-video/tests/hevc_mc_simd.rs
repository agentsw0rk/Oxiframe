//! Differenztest der x86-Filterkerne der HEVC-Bewegungskompensation (`third_party/rust_h265/src/mc_x86.rs`)
//! gegen die skalaren Formeln. Rundenzahl über `HEVC_MC_ROUNDS` (Standard 20 000).
#![cfg(target_arch = "x86_64")]

#[test]
fn mc_kernels_match_scalar() {
    let rounds = std::env::var("HEVC_MC_ROUNDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(20_000);
    rust_h265::mc_x86_selftest(rounds).unwrap();
}
