use crate::{
    common_traits::key_like_with_bounds::KeyLikeWithBounds, storage_types::StorageAddress,
    utils::Bytes32,
};
use ruint::aliases::B160;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct WarmStorageKey {
    pub address: B160,
    pub key: Bytes32,
}

impl PartialOrd for WarmStorageKey {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for WarmStorageKey {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        match self.address.as_limbs().cmp(&other.address.as_limbs()) {
            core::cmp::Ordering::Equal => self.key.cmp(&other.key),
            a => a,
        }
    }
}

impl KeyLikeWithBounds for WarmStorageKey {
    type Subspace = B160;

    fn lower_bound(subspace: Self::Subspace) -> Self {
        Self {
            address: subspace,
            key: Bytes32::ZERO,
        }
    }

    fn upper_bound(subspace: Self::Subspace) -> Self {
        Self {
            address: subspace,
            key: Bytes32::MAX,
        }
    }
}

impl From<WarmStorageKey> for StorageAddress<crate::types_config::EthereumIOTypesConfig> {
    fn from(value: WarmStorageKey) -> Self {
        Self {
            address: value.address,
            key: value.key,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct StorageDiff {
    pub key: WarmStorageKey,
    pub previous_value: Bytes32,
}

pub fn derive_flat_storage_key(address: &B160, key: &Bytes32) -> Bytes32 {
    use crypto::blake2s::Blake2s256;
    use crypto::MiniDigest;
    let mut hasher = Blake2s256::new();
    derive_flat_storage_key_with_hasher(address, key, &mut hasher)
}

#[inline]
pub fn derive_flat_storage_key_with_hasher(
    address: &B160,
    key: &Bytes32,
    hasher: &mut crypto::blake2s::Blake2s256,
) -> Bytes32 {
    let mut extended_address = Bytes32::ZERO;
    extended_address.as_u8_array_mut()[12..]
        .copy_from_slice(&address.to_be_bytes::<{ B160::BYTES }>());
    Bytes32::from_array(hasher.hash_node(extended_address.as_u8_array_ref(), key.as_u8_array_ref()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crypto::{blake2s::Blake2s256, MiniDigest};

    #[test]
    fn padded_address_and_key_follow_any_buffered_input() {
        let address = B160::from_be_bytes([0x5a; 20]);
        let key = Bytes32::from_array(core::array::from_fn(|i| i as u8));
        let mut hasher = Blake2s256::new();
        for n in [0, 1, 63, 64, 65, 128, 0] {
            let prefix = &[0xab; 128][..n];
            hasher.update(prefix);
            let mut reference = Blake2s256::new();
            reference.update(prefix);
            reference.update([0; 12]);
            reference.update([0x5a; 20]);
            reference.update(key.as_u8_array_ref());
            assert_eq!(
                derive_flat_storage_key_with_hasher(&address, &key, &mut hasher),
                Bytes32::from_array(reference.finalize())
            );
        }
    }
}
