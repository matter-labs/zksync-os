use std::{fs, path::Path};

use alloy::consensus::Header;
use alloy_rlp::Encodable;
use alloy_rpc_types_debug::ExecutionWitness;
use basic_bootloader::bootloader::{
    block_flow::ethereum::PectraForkHeader, config::BasicBootloaderForwardETHLikeConfig,
    transaction_flow::ethereum::EthereumTransactionFlow, BasicBootloader,
};
use forward_system::{
    run::{result_keeper::ForwardRunningResultKeeper, test_impl::NoopTxCallback},
    system::system_types::ethereum::EthereumStorageSystemTypesWithPostOps,
};
use oracle_provider::{ReadWitnessSource, RunMode};
use serde::Deserialize;
use zk_ee::system::{
    metadata::chain_config::ChainConfig, tracer::NopTracer, validator::NopTxValidator,
};
use zksync_os_tests_common::zksync_tx::encoding::encode_alloy_rpc_tx;

#[derive(Deserialize)]
struct RpcResult<T> {
    result: T,
}

type Block = alloy::rpc::types::Block<alloy::rpc::types::Transaction, alloy::rpc::types::Header>;
type AdvicePublisher = Box<dyn FnMut(&[u64])>;

pub struct Input {
    header: Header,
    transactions: Vec<zksync_os_interface::traits::EncodedTx>,
    witness: ExecutionWitness,
    withdrawals: Vec<u8>,
}

pub fn stage(
    fixture: &Path,
    expected_block: u64,
    expected_transactions: usize,
) -> anyhow::Result<Input> {
    let block: RpcResult<Block> = serde_json::from_slice(&fs::read(fixture.join("block.json"))?)?;
    let witness: RpcResult<ExecutionWitness> =
        serde_json::from_slice(&fs::read(fixture.join("witness.json"))?)?;
    let block = block.result;
    let header: Header = block.header.into();
    anyhow::ensure!(header.number == expected_block, "native input block number");
    let transactions: Vec<_> = block
        .transactions
        .into_transactions()
        .map(encode_alloy_rpc_tx)
        .collect();
    anyhow::ensure!(
        transactions.len() == expected_transactions,
        "native input transaction count"
    );
    let mut withdrawals = Vec::new();
    if let Some(values) = block.withdrawals {
        values.encode(&mut withdrawals);
    }
    Ok(Input {
        header,
        transactions,
        witness: witness.result,
        withdrawals,
    })
}

pub fn construct(input: Input, publish: AdvicePublisher) -> anyhow::Result<([u64; 8], usize)> {
    let Input {
        header,
        transactions,
        witness,
        withdrawals,
    } = input;
    let expected_transactions = transactions.len();
    let oracle = super::oracle::make_eth_block_oracle(
        transactions,
        witness,
        header.clone(),
        withdrawals,
        RunMode::NativeRunSavingForRiscV,
    );
    let mut source = ReadWitnessSource::new_for_native_layout_guest(oracle);
    source.stream_packed_words(publish);
    let chain_config = ChainConfig::read_from_oracle(&mut source).expect("native chain config");
    let mut keeper: ForwardRunningResultKeeper<_, PectraForkHeader> =
        ForwardRunningResultKeeper::new(NoopTxCallback);
    let (mut source, public_output, _) = BasicBootloader::<
        EthereumStorageSystemTypesWithPostOps<_>,
        EthereumTransactionFlow<EthereumStorageSystemTypesWithPostOps<_>>,
    >::run_prepared::<BasicBootloaderForwardETHLikeConfig>(
        source,
        &mut (),
        &mut keeper,
        &mut NopTracer::default(),
        &mut NopTxValidator,
        chain_config,
    )
    .map_err(|err| anyhow::anyhow!("native STF failed: {err:?}"))?;
    anyhow::ensure!(
        keeper.tx_results.len() == expected_transactions,
        "native execution transaction count"
    );
    let gas: u64 = keeper
        .tx_results
        .iter()
        .map(|tx| tx.as_ref().expect("valid transaction").gas_used)
        .sum();
    anyhow::ensure!(header.gas_used == gas, "native STF gas used");
    let bytes = public_output.as_u8_ref();
    anyhow::ensure!(
        bytes == header.hash_slow().as_slice(),
        "native STF public hash"
    );
    let outputs = std::array::from_fn(|i| {
        u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()).into()
    });
    let count = source.finish_packed_stream().expect("native advice sink");
    Ok((outputs, count))
}
