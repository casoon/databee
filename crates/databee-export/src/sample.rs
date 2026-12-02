//! Deterministic sampling by a keyed hash of the primary key. Pure.
//!
//! `percent` is not `TABLESAMPLE`: a row is in the sample if the HMAC of its key under the
//! seed falls below the share. The same data and seed give the same rows on every run and
//! every server, and a row's membership does not depend on the other rows.

use hmac::{Hmac, Mac};
use sha2::Sha256;

/// Whether the row with this primary key (text form of each column) is in a sample of
/// `percent` (above 0, up to 100) percent under `seed`.
pub fn percent_keeps(seed: u64, percent: f64, key: &[&str]) -> bool {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(&seed.to_be_bytes()).expect("HMAC takes any key length");
    mac.update(b"databee-sample");
    for part in key {
        mac.update(&(part.len() as u32).to_be_bytes());
        mac.update(part.as_bytes());
    }
    let digest = mac.finalize().into_bytes();
    let h = u64::from_be_bytes(digest[..8].try_into().expect("8 bytes"));
    // Parts per million of 2^64, rounded: the threshold is exact integer arithmetic.
    let ppm = (percent * 10_000.0).round().clamp(0.0, 1_000_000.0) as u128;
    let threshold = ppm * (1u128 << 64) / 1_000_000;
    u128::from(h) < threshold
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_share_is_about_right_and_stable() {
        let keys: Vec<String> = (0..20_000).map(|i| i.to_string()).collect();
        let picked = |seed, pct| {
            keys.iter()
                .filter(|k| percent_keeps(seed, pct, &[k.as_str()]))
                .count()
        };
        let ten = picked(1, 10.0);
        assert!((1800..2200).contains(&ten), "{ten}");
        assert_eq!(picked(1, 10.0), ten);
        assert_ne!(picked(2, 10.0), 0);
        assert_eq!(picked(1, 100.0), keys.len());
        // Another seed picks other rows.
        let a: Vec<bool> = keys
            .iter()
            .take(200)
            .map(|k| percent_keeps(1, 50.0, &[k]))
            .collect();
        let b: Vec<bool> = keys
            .iter()
            .take(200)
            .map(|k| percent_keeps(2, 50.0, &[k]))
            .collect();
        assert_ne!(a, b);
        // A smaller share is a subset of a larger one.
        for k in &keys[..500] {
            if percent_keeps(1, 5.0, &[k]) {
                assert!(percent_keeps(1, 20.0, &[k]));
            }
        }
    }
}
