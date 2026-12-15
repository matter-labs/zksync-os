use std::collections::BTreeMap;
use std::collections::HashMap;

use super::*;
use basic_system::system_implementation::ethereum_storage_model::caches::account_properties::EthereumAccountProperties;
use basic_system::system_implementation::ethereum_storage_model::ETHEREUM_ACCOUNT_INITIAL_STATE_QUERY_ID;
use basic_system::system_implementation::ethereum_storage_model::*;
use ruint::aliases::B160;
use std::alloc::Global;
use vec_trait::VecCtor;
use zk_ee::utils::Bytes32;

#[derive(Debug, Clone)]
// #[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InMemoryEthereumInitialAccountStateResponder<P = BTreeMap<Bytes32, Vec<u8>>> {
    pub state_root: [u8; 32],
    pub source: HashMap<B160, EthereumAccountProperties>,
    pub preimages_oracle: P,
    interner: BoxInterner<Global>,
    hasher: crypto::sha3::Keccak256,
}

impl<P> InMemoryEthereumInitialAccountStateResponder<P> {
    const SUPPORTED_QUERY_IDS: &[u32] = &[ETHEREUM_ACCOUNT_INITIAL_STATE_QUERY_ID];

    pub fn new(
        state_root: [u8; 32],
        source: HashMap<B160, EthereumAccountProperties>,
        preimages_oracle: P,
    ) -> Self {
        use crypto::MiniDigest;
        Self {
            state_root,
            source,
            preimages_oracle,
            interner: BoxInterner::with_capacity_in(1 << 26, Global),
            hasher: crypto::sha3::Keccak256::new(),
        }
    }
}

impl<P: basic_system::system_implementation::ethereum_storage_model::PreimagesOracle>
    OracleQueryProcessor for InMemoryEthereumInitialAccountStateResponder<P>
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

        let address = B160::read_input(memory, input_word).expect("must read the address");

        let account = if let Some(data) = self.source.get(&address).copied() {
            data
        } else {
            // there are some values that didn't show up in witness,
            // but we still have to check them (namely - constructed addresses)
            use crypto::MiniDigest;
            let hash = crypto::sha3::Keccak256::digest(address.to_be_bytes::<20>());
            let digits = digits_from_key(&hash);
            let path = Path::new(&digits);
            // make MPT...
            self.interner.reset();
            let mut accounts_mpt: EthereumMPT<'_, Global, VecCtor, false> =
                EthereumMPT::new_in(self.state_root, &mut self.interner, Global).unwrap();
            if let Ok(encoding) = accounts_mpt.get(
                path,
                &mut self.preimages_oracle,
                &mut self.interner,
                &mut self.hasher,
            ) {
                if !encoding.is_empty() {
                    EthereumAccountProperties::parse_from_rlp_bytes(encoding)
                        .expect("must parse account data")
                } else {
                    EthereumAccountProperties::EMPTY_ACCOUNT
                }
            } else {
                // we can provide random garbage, if it was unobserved at the end
                EthereumAccountProperties::EMPTY_ACCOUNT
            }
        };

        respond_to_every_target(
            mode,
            memory_response(&account),
            native_run_responses,
            guest_run_responses,
        );
    }
}
