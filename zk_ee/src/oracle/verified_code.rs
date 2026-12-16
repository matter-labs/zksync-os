use crate::utils::Bytes32;
use crypto::{blake2s::Blake2s256, MiniDigest};

/// Batch-local copies of verified preimages. Each block still consumes
/// its complete oracle response and pays the full decommitment charge.
#[repr(align(8))]
pub struct VerifiedCode {
    data: [u8; 384 * 1024],
    entries: [(Bytes32, usize, usize); 32],
    count: usize,
    end: usize,
}

impl VerifiedCode {
    pub const fn empty() -> Self {
        Self {
            data: [0; 384 * 1024],
            entries: [(Bytes32::zero(), 0, 0); 32],
            count: 0,
            end: 0,
        }
    }

    pub fn verify(&mut self, hash: &Bytes32, bytes: &[u8]) -> bool {
        for (key, start, end) in &self.entries[..self.count] {
            if key == hash {
                return &self.data[*start..*end] == bytes;
            }
        }
        if Bytes32::from_array(Blake2s256::digest(bytes)) != *hash {
            return false;
        }
        let start = self.end.next_multiple_of(8);
        if self.count < self.entries.len() && bytes.len() <= self.data.len() - start {
            self.end = start + bytes.len();
            self.data[start..self.end].copy_from_slice(bytes);
            self.entries[self.count] = (*hash, start, self.end);
            self.count += 1;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_exact_verified_bytes_can_hit() {
        let mut cache = VerifiedCode::empty();
        let data = [42; 71];
        let key = Bytes32::from_array(Blake2s256::digest(&data));
        let mut changed = data;
        changed[70] ^= 1;
        assert!(!cache.verify(&key, &changed));
        assert_eq!(cache.count, 0);
        assert!(cache.verify(&key, &data));
        assert!(cache.verify(&key, &data));
        assert!(!cache.verify(&key, &changed));
        assert!(!cache.verify(&key, &data[..70]));
        assert!(!cache.verify(&Bytes32::zero(), &data));
        assert_eq!(cache.count, 1);
    }

    #[test]
    fn saturated_cache_still_checks_misses() {
        let mut cache = VerifiedCode::empty();
        for i in 0..34 {
            let data = [i; 67];
            let key = Bytes32::from_array(Blake2s256::digest(&data));
            assert!(cache.verify(&key, &data));
            assert!(!cache.verify(&key, &[0; 65]));
        }
        assert_eq!(cache.count, 32);
        cache.count = 0;
        cache.end = cache.data.len() - 3;
        let key = Bytes32::from_array(Blake2s256::digest(&[1; 8]));
        assert!(cache.verify(&key, &[1; 8]));
        assert_eq!(cache.count, 0);
        assert!(!cache.verify(&key, &[2; 8]));
    }
}
