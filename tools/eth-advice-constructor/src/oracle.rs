//! Copied fixture oracle from tests/rig/src/chain.rs at ef6a87b2.
//! Kept here so this temporary native tool does not link the Airbender runner.
use alloy::consensus::Header;
use alloy::hex;
use alloy_rlp::{Decodable, Encodable};
use basic_system::system_implementation::ethereum_storage_model::{
    caches::account_properties::EthereumAccountProperties, vec_trait::VecCtor, EthereumMPT,
};
use basic_system::system_implementation::ethereum_storage_model::{
    ByteBuffer, Interner, InterningBuffer, PreimagesOracle,
};
use forward_system::run::{query_processors::*, PreimageSource};
use std::sync::Arc;

#[derive(Clone)]
struct Shared(Arc<HashMap<Bytes32, alloy::primitives::Bytes>>);

impl PreimageSource for Shared {
    fn get_preimage(&mut self, hash: Bytes32) -> Option<Vec<u8>> {
        self.0.get(&hash).map(|p| p.to_vec())
    }
}

impl PreimagesOracle for Shared {
    fn provide_preimage<'a, I: Interner<'a> + 'a>(
        &mut self,
        key: &[u8; 32],
        interner: &mut I,
    ) -> Result<&'a [u8], ()> {
        let data = self.0.get(&Bytes32::from_array(*key)).ok_or(())?;
        let mut buffer = interner.get_buffer(data.len())?;
        buffer.write_slice(data);
        Ok(buffer.flush())
    }
}
use log::{info, warn};
use oracle_provider::{RunMode, ZkEENonDeterminismSource};
use ruint::aliases::B160;
use std::{alloc::Global, collections::HashMap};
use zk_ee::{
    common_structs::da_commitment_scheme::DACommitmentScheme,
    system::metadata::chain_config::ChainConfig, utils::Bytes32,
};
use zksync_os_interface::traits::{EncodedTx, TxListSource};
pub fn make_eth_block_oracle(
    transactions: Vec<EncodedTx>,
    witness: alloy_rpc_types_debug::ExecutionWitness,
    block_header: Header,
    withdrawals: Vec<u8>,
    mode: RunMode,
    recoveries: Option<
        std::sync::mpsc::Receiver<
            callable_oracles::field_hints::recovery_prefetch::PreparedRecovery,
        >,
    >,
) -> ZkEENonDeterminismSource {
    use crypto::MiniDigest;

    let mut headers: Vec<Header> = witness
        .headers
        .iter()
        .map(|el| {
            let mut slice: &[u8] = &el.0;
            Header::decode(&mut slice).unwrap()
        })
        .collect();

    assert!(!headers.is_empty());
    assert!(headers.is_sorted_by(|a, b| a.number < b.number));
    headers.reverse();
    assert_eq!(headers.len(), witness.headers.len());

    let block_number = headers[0].number + 1;
    assert_eq!(block_number, block_header.number);

    let mut headers_encodings: Vec<_> = witness.headers.iter().map(|el| el.0.to_vec()).collect();
    headers_encodings.reverse();

    let initial_root = headers[0].state_root;

    let inputs = witness.state.iter().chain(&witness.codes);
    let hashes = super::preimages::hash(inputs.map(|el| el.as_ref()));
    let mut index = HashMap::with_capacity(hashes.len());
    for (el, hash) in witness.state.into_iter().chain(witness.codes).zip(hashes) {
        index.insert(Bytes32::from_array(hash), el);
    }
    let mut oracle = Shared(Arc::new(index));
    let preimage_source = oracle.clone();

    let mut hasher = crypto::sha3::Keccak256::new();

    // we will do some really bad heuristics here
    use basic_system::system_implementation::ethereum_storage_model::digits_from_key;
    use basic_system::system_implementation::ethereum_storage_model::BoxInterner;
    use basic_system::system_implementation::ethereum_storage_model::Path;

    let mut interner = BoxInterner::with_capacity_in(1 << 26, Global);
    let mut accounts_mpt: EthereumMPT<'_, Global, VecCtor, false> =
        EthereumMPT::new_in(initial_root.0, &mut interner, Global).unwrap();
    let mut account_properties = HashMap::<B160, EthereumAccountProperties>::new();
    let addresses = witness.keys.iter().filter(|el| el.len() == 20);
    let hashes = super::preimages::hash(addresses.clone().map(|el| el.as_ref()));
    for (el, hash) in addresses.zip(hashes) {
        {
            let digits = digits_from_key(&hash);
            let path = Path::new(&digits);
            if let Ok(props) = accounts_mpt.get(path, &mut oracle, &mut interner, &mut hasher) {
                let props = EthereumAccountProperties::parse_from_rlp_bytes(props)
                    .expect("must parse account data");
                let key = B160::from_be_bytes::<20>(el[..].try_into().unwrap());
                account_properties.insert(key, props);
            } else {
                warn!(
                    "Account 0x{} is in preimages list, but there is no MTP witness to get its properties",
                    hex::encode(el)
                );
            }
        }
    }

    info!("Will try to run {} transactions", transactions.len());

    let tx_source = TxListSource {
        transactions: transactions.into(),
    };

    let mut target_header_encoding = vec![];
    block_header.encode(&mut target_header_encoding);

    let target_header_responder = EthereumTargetBlockHeaderResponder {
        target_header: block_header,
        target_header_encoding,
    };
    let tx_data_responder = TxDataResponder {
        tx_source,
        next_tx: None,
        next_tx_format: None,
        next_tx_from: None,
    };
    let da_commitment_scheme_responder = DACommitmentSchemeResponder {
        da_commitment_scheme: Some(DACommitmentScheme::None),
    };
    let chain_config_responder = ChainConfigResponder {
        chain_config: ChainConfig::default(),
    };
    let preimage_responder = GenericPreimageResponder { preimage_source };
    let initial_account_state_responder = InMemoryEthereumInitialAccountStateResponder::new(
        initial_root.0,
        account_properties.clone(),
        oracle.clone(),
    );
    let initial_values_responder =
        InMemoryEthereumInitialStorageSlotValueResponder::new(account_properties, oracle);

    let cl_responder = EthereumCLResponder {
        withdrawals_list: withdrawals,
        parent_headers_list: headers,
        parent_headers_encodings_list: headers_encodings,
    };

    let mut oracle = ZkEENonDeterminismSource::new(mode);
    oracle.add_external_processor(chain_config_responder);
    oracle.add_external_processor(target_header_responder);
    oracle.add_external_processor(tx_data_responder);
    oracle.add_external_processor(preimage_responder);
    oracle.add_external_processor(initial_account_state_responder);
    oracle.add_external_processor(initial_values_responder);
    oracle.add_external_processor(cl_responder);
    oracle.add_external_processor(da_commitment_scheme_responder);
    if mode.produces_native_run_responses() {
        // the callable oracles set up for a querier in this process (the old-protocol blob
        // commitment differs, and reads no guest memory)
        oracle.add_external_processor(
            callable_oracles::blob_kzg_commitment::NativeBlobCommitmentAndProofQuery,
        );
        oracle.add_external_processor(callable_oracles::arithmetic::NativeArithmeticQuery);
        if let Some(recoveries) = recoveries {
            use callable_oracles::field_hints::recovery_prefetch::NativeFieldOpsWithRecovery;
            oracle.add_external_processor(NativeFieldOpsWithRecovery::new(recoveries));
        } else {
            oracle.add_external_processor(callable_oracles::field_hints::NativeFieldOpsQuery);
        }
    } else {
        oracle.add_external_processor(
            callable_oracles::blob_kzg_commitment::BlobCommitmentAndProofQuery,
        );
        oracle.add_external_processor(callable_oracles::arithmetic::ArithmeticQuery);
        oracle.add_external_processor(callable_oracles::field_hints::FieldOpsQuery);
    }
    oracle.add_external_processor(UARTPrintResponder);

    oracle
}
