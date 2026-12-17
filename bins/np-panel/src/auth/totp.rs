// SPDX-License-Identifier: AGPL-3.0-or-later
//! Authenticator-app codes for panel logins: TOTP (RFC 6238) as every authenticator app makes
//! them, with HMAC-SHA1, 6 digits and 30-second steps. A code is good for its own step and the
//! steps on either side (clocks drift), and only once: the store keeps the last step used.

use data_encoding::BASE32_NOPAD;
use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;

/// Seconds per code.
pub const STEP_S: u64 = 30;
/// Digits per code.
pub const DIGITS: usize = 6;
/// Bytes of a new secret (160 bits, as RFC 4226 recommends).
const SECRET_BYTES: usize = 20;
/// The name authenticator apps show above the code.
pub const ISSUER: &str = "Project NP Panel";
/// How many steps before and after now a code may be from.
const DRIFT_STEPS: u64 = 1;

/// A new random secret.
///
/// # Errors
///
/// When the system has no randomness.
pub fn new_secret() -> Result<Vec<u8>, getrandom::Error> {
    let mut secret = vec![0_u8; SECRET_BYTES];
    getrandom::fill(&mut secret)?;
    Ok(secret)
}

/// The secret as people type it into an authenticator app (Base32).
pub fn secret_text(secret: &[u8]) -> String {
    BASE32_NOPAD.encode(secret)
}

/// The code of `secret` for the 30-second `step`.
pub fn code(secret: &[u8], step: u64) -> u32 {
    let Ok(mut mac) = <Hmac<Sha1> as KeyInit>::new_from_slice(secret) else {
        return u32::MAX;
    };
    mac.update(&step.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = usize::from(digest[digest.len() - 1] & 0x0F);
    let value = u32::from_be_bytes([
        digest[offset] & 0x7F,
        digest[offset + 1],
        digest[offset + 2],
        digest[offset + 3],
    ]);
    value % 10_u32.pow(DIGITS as u32)
}

/// The step `code` (6 digits, spaces allowed) of `secret` is from, near `now_s`; `None` when it
/// is no code of those steps.
pub fn check(secret: &[u8], code_text: &str, now_s: u64) -> Option<u64> {
    let digits: String = code_text.chars().filter(|letter| *letter != ' ').collect();
    if digits.len() != DIGITS || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let given: u32 = digits.parse().ok()?;
    let now = now_s / STEP_S;
    let mut found = None;
    // Every step is checked, so the time taken says nothing about which one matched.
    for step in now.saturating_sub(DRIFT_STEPS)..=now.saturating_add(DRIFT_STEPS) {
        if code(secret, step) == given && found.is_none() {
            found = Some(step);
        }
    }
    found
}

/// The `otpauth://` link of `secret` for `username`: what the setup QR code holds.
pub fn setup_uri(secret: &[u8], username: &str) -> String {
    let issuer = ISSUER.replace(' ', "%20");
    let name: String = username
        .chars()
        .filter(|letter| letter.is_ascii_alphanumeric() || "_-.".contains(*letter))
        .collect();
    format!(
        "otpauth://totp/{issuer}:{name}?secret={}&issuer={issuer}&algorithm=SHA1&digits={DIGITS}&period={STEP_S}",
        secret_text(secret)
    )
}

/// `text` as a QR code in SVG: black squares on white, with the quiet zone around them.
pub fn qr_svg(text: &str) -> Option<String> {
    const QUIET: usize = 4;
    let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
    let width = code.width();
    let side = width + 2 * QUIET;
    let mut path = String::new();
    for (index, color) in code.to_colors().into_iter().enumerate() {
        if color == qrcode::Color::Dark {
            let (x, y) = (index % width + QUIET, index / width + QUIET);
            path.push_str(&format!("M{x} {y}h1v1h-1z"));
        }
    }
    Some(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {side} {side}\" \
         shape-rendering=\"crispEdges\"><rect width=\"{side}\" height=\"{side}\" fill=\"#fff\"/>\
         <path d=\"{path}\" fill=\"#000\"/></svg>"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The SHA-1 secret of RFC 6238's test vectors.
    const RFC_SECRET: &[u8] = b"12345678901234567890";

    #[test]
    fn codes_match_the_rfc_6238_test_vectors() {
        // RFC 6238 appendix B gives 8 digits; the last 6 are the 6-digit code.
        for (time, eight) in [
            (59, 94_287_082),
            (1_111_111_109, 7_081_804),
            (1_111_111_111, 14_050_471),
            (1_234_567_890, 89_005_924),
            (2_000_000_000, 69_279_037),
        ] {
            assert_eq!(code(RFC_SECRET, time / STEP_S), eight % 1_000_000, "{time}");
        }
    }

    #[test]
    fn a_code_is_good_for_its_step_and_the_ones_beside_it() {
        let now = 1_234_567_890;
        let step = now / STEP_S;
        let text = format!("{:06}", code(RFC_SECRET, step));
        assert_eq!(check(RFC_SECRET, &text, now), Some(step));
        let spaced = format!("{} {}", &text[..3], &text[3..]);
        assert_eq!(check(RFC_SECRET, &spaced, now), Some(step));
        assert_eq!(check(RFC_SECRET, &text, now + STEP_S), Some(step));
        assert_eq!(check(RFC_SECRET, &text, now - STEP_S), Some(step));
        assert_eq!(check(RFC_SECRET, &text, now + 2 * STEP_S), None);
        assert_eq!(check(RFC_SECRET, "12345", now), None);
        assert_eq!(check(RFC_SECRET, "abcdef", now), None);
        assert_eq!(check(RFC_SECRET, "", now), None);
    }

    #[test]
    fn the_setup_link_names_the_panel_and_the_user() {
        let uri = setup_uri(RFC_SECRET, "jake");
        assert_eq!(
            uri,
            "otpauth://totp/Project%20NP%20Panel:jake?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ\
             &issuer=Project%20NP%20Panel&algorithm=SHA1&digits=6&period=30"
        );
        let svg = qr_svg(&uri).expect("qr");
        assert!(svg.starts_with("<svg") && svg.contains("<path d=\"M"));
        assert_eq!(new_secret().expect("secret").len(), SECRET_BYTES);
    }
}
