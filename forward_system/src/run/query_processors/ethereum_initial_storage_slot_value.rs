use std::collections::HashMap;

use super::*;
use basic_system::system_implementation::ethereum_storage_model::digits_from_key;
use basic_system::system_implementation::ethereum_storage_model::vec_trait::VecCtor;
use basic_system::system_implementation::ethereum_storage_model::BoxInterner;
use basic_system::system_implementation::ethereum_storage_model::EthereumMPT;
use basic_system::system_implementation::ethereum_storage_model::Path;
use basic_system::system_implementation::ethereum_storage_model::RLPSlice;
use basic_system::system_implementation::ethereum_storage_model::{
    caches::account_properties::{bytes32_from_rlp_slice, EthereumAccountProperties},
    EMPTY_ROOT_HASH,
};
use std::alloc::Global;
use std::collections::BTreeMap;
use zk_ee::oracle::query_ids::INITIAL_STORAGE_SLOT_VALUE_QUERY_ID;
use zk_ee::storage_types::InitialStorageSlotData;
use zk_ee::storage_types::StorageAddress;

#[derive(Debug, Clone)]
// #[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InMemoryEthereumInitialStorageSlotValueResponder<P = BTreeMap<Bytes32, Vec<u8>>> {
    pub source: HashMap<B160, EthereumAccountProperties>,
    pub preimages_oracle: P,
    interner: BoxInterner<Global>,
    hasher: crypto::sha3::Keccak256,
}

impl<P> InMemoryEthereumInitialStorageSlotValueResponder<P> {
    const SUPPORTED_QUERY_IDS: &[u32] = &[INITIAL_STORAGE_SLOT_VALUE_QUERY_ID];

    pub fn new(source: HashMap<B160, EthereumAccountProperties>, preimages_oracle: P) -> Self {
        use crypto::MiniDigest;
        Self {
            source,
            preimages_oracle,
            interner: BoxInterner::with_capacity_in(1 << 26, Global),
            hasher: crypto::sha3::Keccak256::new(),
        }
    }
}

impl<P: basic_system::system_implementation::ethereum_storage_model::PreimagesOracle>
    OracleQueryProcessor for InMemoryEthereumInitialStorageSlotValueResponder<P>
{
    fn supported_memory_query_ids(&self) -> Vec<u32> {
        Self::SUPPORTED_QUERY_IDS.to_vec()
    }

    fn process_memory_query(
        &mut self,
        query_id: u32,
        input_word: usize,
        memory: &dyn QuerierMemory,
        mode: RunMode,
        native_run_responses: &mut Vec<u32>,
        guest_run_responses: &mut Vec<u32>,
    ) {
        assert!(Self::SUPPORTED_QUERY_IDS.contains(&query_id));

        let (address, key) = read_storage_slot_query(memory, input_word);
        let address = StorageAddress::<EthereumIOTypesConfig> { address, key };

        // println!("Reading for address 0x{:040x} and key {:?}", address.address.as_uint(), address.key);

        let data = self
            .source
            .get(&address.address)
            .copied()
            .unwrap_or(EthereumAccountProperties::EMPTY_ACCOUNT);
        let initial_root = data.storage_root;
        let mut value = Bytes32::ZERO;
        if !data.is_empty() && initial_root != EMPTY_ROOT_HASH {
            // println!("Expecting non-empty value");
            use crypto::MiniDigest;
            let hash = crypto::sha3::Keccak256::digest(address.key.as_u8_array_ref());
            let digits = digits_from_key(&hash);
            let path = Path::new(&digits);
            // make MPT...
            self.interner.reset();
            let mut accounts_mpt: EthereumMPT<'_, Global, VecCtor, false> =
                EthereumMPT::new_in(initial_root.as_u8_array(), &mut self.interner, Global)
                    .unwrap();
            let Ok(encoding) = accounts_mpt.get(
                path,
                &mut self.preimages_oracle,
                &mut self.interner,
                &mut self.hasher,
            ) else {
                panic!(
                    "Failed to get initial storage slot value for address 0x{:040x} and key {:?}",
                    address.address.as_uint(),
                    address.key,
                );
            };
            if !encoding.is_empty() {
                // strip one more RLP
                let rlp_slice = RLPSlice::from_slice(encoding).unwrap();
                value = bytes32_from_rlp_slice(&rlp_slice).unwrap();
            }
        };
        let is_new = value.is_zero();
        let initial_value = InitialStorageSlotData::<EthereumIOTypesConfig> {
            is_new_storage_slot: is_new,
            initial_value: value,
        };

        respond_to_every_target(
            mode,
            memory_response(&initial_value),
            native_run_responses,
            guest_run_responses,
        );
    }
}
