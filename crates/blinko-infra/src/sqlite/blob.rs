//! Codec for the `note_embeddings.embedding` BLOB.
//!
//! The writer (`sqlite::rag_jobs`) and the reader (`sqlite::rag`) must agree on
//! this format byte for byte. When they did not, the failure mode would be a
//! silent "no search results" rather than an error, so the codec lives in one
//! place instead of being written twice.
//!
//! Format: little-endian `f32` per dimension, no header. The dimension count is
//! recovered from `len / 4`, and the `dimensions` column is only a cross-check:
//! storing a header would duplicate it, and surviving a mismatch means the read
//! path returns nothing instead of scoring garbage.

/// Packs a vector. Little-endian is chosen because it is a fixed, documented byte
/// order; the platform's own order would make the file non-portable.
pub(crate) fn encode(values: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(values.len() * 4);
    for value in values {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

/// Unpacks a vector. `None` means the row cannot be used: a length that is not a
/// multiple of four is a corrupt row, not a zero-length vector.
pub(crate) fn decode(bytes: &[u8]) -> Option<Vec<f32>> {
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    Some(
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_exactly() {
        let values = vec![0.0_f32, 1.0, -1.0, 0.5, 1e-7, 12345.678];
        let bytes = encode(&values);
        assert_eq!(bytes.len(), values.len() * 4);
        assert_eq!(decode(&bytes).expect("decodes"), values);
    }

    #[test]
    fn an_empty_vector_round_trips_but_a_ragged_one_is_rejected() {
        assert_eq!(
            decode(&encode(&[])).expect("empty decodes"),
            Vec::<f32>::new()
        );
        // Three bytes cannot be one and a half floats; scoring it would be a bug.
        assert!(decode(&[1, 2, 3]).is_none());
    }
}
