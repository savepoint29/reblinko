use pbkdf2::pbkdf2_hmac;
use rand::RngCore;
use sha2::Sha512;
use subtle::ConstantTimeEq;

use blinko_core::{
    AppResult,
    ports::{auth::PasswordVerifier, setup::PasswordHasher},
};

const ITERATIONS: u32 = 1_000;
const DERIVED_KEY_BYTES: usize = 64;

#[derive(Clone, Copy, Debug, Default)]
pub struct LegacyPasswordVerifier;

#[derive(Clone, Copy, Debug, Default)]
pub struct LegacyPasswordHasher;

impl PasswordVerifier for LegacyPasswordVerifier {
    fn verify(&self, password: &str, encoded_hash: &str) -> bool {
        let mut parts = encoded_hash.split(':');
        let Some("pbkdf2") = parts.next() else {
            return false;
        };
        let (Some(salt_hex), Some(expected_hex), None) = (parts.next(), parts.next(), parts.next())
        else {
            return false;
        };

        let Ok(expected) = hex::decode(expected_hex) else {
            return false;
        };
        if expected.len() != DERIVED_KEY_BYTES {
            return false;
        }

        // Blinko 1.8.8 passes the hex salt *string* to Node's pbkdf2, which encodes
        // it as UTF-8, so the effective salt is the 32 ASCII bytes of the hex text.
        // This verifier previously hex-decoded the salt first, which made every
        // legacy password fail. Accept both forms: the upstream one first, then the
        // decoded variant for hashes written by earlier builds of this crate.
        let mut salts = vec![salt_hex.as_bytes().to_vec()];
        if let Ok(decoded) = hex::decode(salt_hex) {
            salts.push(decoded);
        }

        salts.iter().any(|salt| {
            let mut derived = [0_u8; DERIVED_KEY_BYTES];
            pbkdf2_hmac::<Sha512>(password.as_bytes(), salt, ITERATIONS, &mut derived);
            bool::from(derived.as_slice().ct_eq(expected.as_slice()))
        })
    }
}

impl PasswordHasher for LegacyPasswordHasher {
    fn hash(&self, password: &str) -> AppResult<String> {
        let mut salt = [0_u8; 16];
        rand::thread_rng().fill_bytes(&mut salt);
        let salt_hex = hex::encode(salt);

        // Must match Blinko 1.8.8 byte for byte so a rollback to the Node
        // application can still verify hashes written by this binary.
        let mut derived = [0_u8; DERIVED_KEY_BYTES];
        pbkdf2_hmac::<Sha512>(
            password.as_bytes(),
            salt_hex.as_bytes(),
            ITERATIONS,
            &mut derived,
        );

        Ok(format!("pbkdf2:{salt_hex}:{}", hex::encode(derived)))
    }
}

#[cfg(test)]
mod hash_tests {
    use blinko_core::ports::{auth::PasswordVerifier, setup::PasswordHasher};
    use pbkdf2::pbkdf2_hmac;
    use sha2::Sha512;

    use super::{DERIVED_KEY_BYTES, ITERATIONS, LegacyPasswordHasher, LegacyPasswordVerifier};

    #[test]
    fn generated_password_hash_is_legacy_compatible() {
        let encoded = LegacyPasswordHasher
            .hash("docker-alpha-password")
            .expect("hash password");
        assert!(encoded.starts_with("pbkdf2:"));
        assert!(LegacyPasswordVerifier.verify("docker-alpha-password", &encoded));
        assert!(!LegacyPasswordVerifier.verify("wrong-password", &encoded));
    }

    /// Vector produced by Blinko 1.8.8 (`pbkdf2(password, salt, 1000, 64, 'sha512')`
    /// where the salt is the UTF-8 bytes of the hex string, not the decoded salt).
    #[test]
    fn verifies_upstream_node_hash_vector() {
        const ENCODED: &str = "pbkdf2:00112233445566778899aabbccddeeff:b3fb134673424b4d11e5cb432dac8d701ce284b671130aa53f6f334d5c1f4e430098b5ab64c211187a6f16a4e35b6da10fe7c3334b7bf48e164aa933f3723483";

        assert!(LegacyPasswordVerifier.verify("blinko-legacy-probe", ENCODED));
        assert!(!LegacyPasswordVerifier.verify("blinko-legacy-probe ", ENCODED));
    }

    /// Hashes written by the earlier salt-decoding implementation must keep working.
    #[test]
    fn verifies_decoded_salt_hashes_from_previous_builds() {
        let salt = [7_u8; 16];
        let salt_hex = hex::encode(salt);
        let mut derived = [0_u8; DERIVED_KEY_BYTES];
        pbkdf2_hmac::<Sha512>(b"legacy-build-password", &salt, ITERATIONS, &mut derived);
        let encoded = format!("pbkdf2:{salt_hex}:{}", hex::encode(derived));

        assert!(LegacyPasswordVerifier.verify("legacy-build-password", &encoded));
    }
}
