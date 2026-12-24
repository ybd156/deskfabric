//! Account credential helpers: username / password validation and Argon2id hashing.
//!
//! Only the Argon2 PHC string (`$argon2id$...`) is persisted; plaintext passwords
//! never reach the database or the audit log.

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;

use rd_protocol::ErrorCode;

/// Normalise and validate an account username: trimmed, lowercased, 3..=32 chars,
/// starting with `[a-z0-9]`, followed by `[a-z0-9_.-]`.
pub fn normalize_username(raw: &str) -> Option<String> {
    let u = raw.trim().to_ascii_lowercase();
    let n = u.chars().count();
    if !(3..=32).contains(&n) {
        return None;
    }
    let first = u.chars().next()?;
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return None;
    }
    if !u
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'))
    {
        return None;
    }
    Some(u)
}

/// 8..=128 characters, no control characters.
pub fn valid_password(p: &str) -> bool {
    let n = p.chars().count();
    (8..=128).contains(&n) && !p.chars().any(|c| c.is_control())
}

/// Hash a password with Argon2id (default parameters) and a fresh random salt.
pub fn hash_password(password: &str) -> Result<String, ErrorCode> {
    // Salt from the OS CSPRNG already used by the relay (16 bytes → 22-char b64).
    let salt = SaltString::encode_b64(&crate::util::rand_bytes(16))
        .map_err(|_| ErrorCode::Internal)?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|_| ErrorCode::Internal)
}

/// Constant-time-ish verification of a password against a stored PHC string.
pub fn verify_password(password: &str, hash: &str) -> bool {
    match PasswordHash::new(hash) {
        Ok(parsed) => Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn username_rules() {
        assert_eq!(normalize_username("  Alice_1 ").as_deref(), Some("alice_1"));
        assert_eq!(normalize_username("a.b-c"), Some("a.b-c".to_string()));
        assert_eq!(normalize_username("ab"), None);
        assert_eq!(normalize_username("-abc"), None);
        assert_eq!(normalize_username("abc def"), None);
        assert_eq!(normalize_username("用户"), None);
        assert_eq!(normalize_username(&"a".repeat(33)), None);
    }

    #[test]
    fn password_rules() {
        assert!(!valid_password("1234567"));
        assert!(valid_password("12345678"));
        assert!(valid_password(&"x".repeat(128)));
        assert!(!valid_password(&"x".repeat(129)));
        assert!(!valid_password("abc\u{0007}defg"));
    }

    #[test]
    fn hash_and_verify_roundtrip() {
        let h = hash_password("correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_password("correct horse battery", &h));
        assert!(!verify_password("wrong password", &h));
        assert!(!verify_password("correct horse battery", "not-a-hash"));
    }
}
