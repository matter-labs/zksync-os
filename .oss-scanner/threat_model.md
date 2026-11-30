# Threat model: ZKsync OS

## What this project does and where untrusted input enters

ZKsync OS is the state transition function (STF) of the ZKsync chains of the ZKsync OS chain type. Given a block
(its transactions and block context) and the state before it, it computes the state after it, the pubdata, and
everything L1 needs to settle the block. The same Rust code runs twice:

- Forward mode, on the sequencer: `forward_system` built with the `production` feature set, which the server links.
  It also serves call simulation (`eth_call`, gas estimation), which skips validation and fees.
- Proving mode: the RISC-V guest in `zksync_os/` (wiring in `proof_running_system/`), proved by ZKsync Airbender.
  Production uses the `singleblock-batch` and `multiblock-batch` builds of `zksync_os/dump_bin.sh`. Every external
  value in this run comes from an oracle that the operator controls, and only this run is committed to L1.

The crates (see `AGENTS.md`):

- `basic_bootloader/`: the block and transaction flow. It parses every transaction type, validates (signature,
  nonce, chain id, EIP-7702 authorizations, fees), executes, refunds, processes L1 and upgrade transactions, and
  finishes the block: pubdata, DA commitment, L2->L1 logs tree, and public input.
- `basic_system/`: IO over the flat storage model: the state tree, the account, storage and preimage caches with their
  rollback, interop roots, and resource charging for IO.
- `evm_interpreter/`: the EVM (Osaka), with double accounting of EVM gas and native (proving) resources.
- `system_hooks/`: the precompiles and the system hooks at fixed addresses (L1 messenger `0x7001`, set bytecode
  `0x7002`, interop commitment leaf `0x7004`, mint base token `0x7100`, the temporary contract deployer hook on
  `0x8006`, see `docs/system_hooks.md`). Each hook serves only its designated system contracts; to any other caller it
  looks like an empty account. Its event hooks turn events of `L2InteropRootStorage` and `SystemContext` into the
  interop roots and settlement-layer chain id that the batch output commits to.
- `zk_ee/`: system interfaces, oracle query ids and their `UsizeSerializable` encoding, resources, logs storage,
  `ChainConfig`.
- `callable_oracles/`, `oracle_provider/`: the hints the guest asks for (arithmetic and field hints for crypto, blob
  KZG commitments) and the query routing.
- `supporting_crates/`: `u256`, `delegated_u256`, `modexp`, `keccak`, `nostd_compression`, `solidity_abi`.
- The cryptographic primitives (secp256k1, P-256, BN254, BLS12-381, KZG, hashes) come from the `airbender-crypto`
  crate of airbender-platform, a git dependency whose source is under `$CARGO_HOME/git/checkouts/`. A bug in one of
  them that a precompile or a signature check reaches is in scope.

The STF also drives the L2 system contracts that live in matter-labs/era-contracts (base token, asset tracker, interop,
L1 messenger, `SystemContext`). The order of the calls it makes and the encodings those contracts and L1 expect are part
of its correctness; a mismatch is rated by its effect.

Untrusted input:

- Any L2 account: RLP-encoded transactions (legacy, EIP-2930, EIP-1559, EIP-7702 with its authorization list),
  signatures, calldata, the EVM bytecode it deploys and runs, precompile inputs, and L2->L1 messages and withdrawals
  through the L1 messenger and L2 base token system contracts.
- Any L1 account: L1->L2 priority transactions (ABI-encoded, type `0x7F`), base-token deposits included. L1 only
  validates and charges them; their content is chosen by the user.
- The operator, in proving mode only: every oracle answer (see "Actors and trust" below).

Not untrusted: upgrade transactions (`0x7E`, approved by governance); `ChainConfig`; and service transactions (`0x7D`),
which the operator builds unsigned and which may only call the destination and selector pairs in
`SERVICE_DESTINATION_WHITELIST` (`basic_bootloader/src/bootloader/transaction/rlp_encoded/transaction_types/service_tx.rs`).
Reaching anything else through a service transaction is a finding. The FRI proof transaction (`0x7C`) and the FRI
precompile exist only behind the `fri_precompile` feature, which production leaves off.

## The ZKsync OS team's threat model

The text from here to the end of "Out of scope" is copied unchanged from `.github/security-review-focus.md`, the
threat model the ZKsync OS team keeps for its security reviews. If the two ever differ, that file is authoritative.
The sections after "Out of scope" are specific to this scan.

Applies to the production ZKsync OS state transition function (STF): code built into the proving binary or into `forward_system` with the `production` feature set.

ZKsync OS is the STF of a ZK rollup. The same code runs in forward mode (sequencer, `forward_system`) and proving mode (RISC-V, `proof_running_system` / `zksync_os`, proved by Airbender). **Proving mode is ground truth**: only what the proving run computes is committed to L1.

## Actors and trust

- **Untrusted:** L2 tx senders (tx bytes, signatures, calldata, deployed bytecode); L1 priority tx requesters (content is user-chosen; L1 only validates and charges it).
- **Operator / sequencer:** trusted for liveness, ordering, inclusion and L1 tx filtering decisions; **never trusted for validity**. In proving, every oracle answer is operator-supplied and adversarial: storage reads, tree proofs, preimages, block metadata, blob/KZG data, `L1TxOperatorDecision`.
- **Trusted:** governance and upgrade txs, L1 contracts and verifier, `ChainConfig` (committed via `chain_config_hash`).

## Assets

- Balances, nonces, storage and code in the state tree (`state_root`, `next_free_slot`).
- Base-token backing: L2 supply must stay backed by funds locked in the L1 bridge.
- Everything L1 acts on: chain state commitment, `priority_operations_hash`, `l2_logs_tree_root` (user messages, withdrawals, L1 tx results), `upgrade_tx_hash`, pubdata / DA commitment, `chain_config_hash`, `interop_roots_rolling_hash`, `settlement_layer_chain_id`, the L1 and L2 tx counts, and the first and last block timestamps.
- Imported interop roots: L1 recomputes `interop_roots_rolling_hash` at execution from the roots and timestamps its `MessageRoot` recorded, so a root is checked only if it enters that hash. Roots arrive in operator service txs and are recorded by the event hook on `L2InteropRootStorage`; the settlement-layer chain id arrives the same way through `SystemContext`.
- Provability: every batch committed to L1 must be provable with the current verification key. Batches are FRI-proven before the L1 commit, so an unprovable batch can be recovered by re-sequencing (splitting a block, dropping a tx). This is the planned recovery path, not routine operation; it has never been needed. It means a reorg: bad, but far less severe than a verification-key change. Re-sequencing cannot fix a failure in processing that every block must run (see the High chain-halt impact).

## Impacts

- **Critical, direct and publicly triggerable loss of funds:** a regular L2 or L1 tx steals balances, credits unbacked base token, gets an L2→L1 log or message committed without the state change it attests to (withdrawal without burn, double withdrawal, wrong L1 tx result), makes the chain use an interop root that `interop_roots_rolling_hash` does not commit to, or passes signature verification (of a tx or an EIP-7702 authorization) without the signer's key.
- **High, invalid executions provable:** the proving run relies on an oracle answer it does not constrain (e.g. an unchecked tree proof, preimage or crypto-primitive hint), or lets the operator select an outcome the STF does not explicitly allow.
- **High, chain halt that re-sequencing cannot fix:** proving fails in processing the operator cannot leave out, so no choice of transactions (dropping, force-reverting, splitting the block) lets the chain progress, and recovery needs a new verification key. Examples: a bug in the part of the bootloader that runs before the first tx, or a bug in the hashing of an L1 tx that makes it impossible to force-revert.

  This is **not** the usual DoS triggered by a transaction. If dropping or force-reverting the offending tx avoids the failure, the finding is the Medium impact below, however cheap or repeatable the attack is. No finding of this High kind has been confirmed so far. Rate one High only with an argument for why re-sequencing cannot avoid the failure.
- **Medium, valid executions unprovable:** attacker-controlled content makes proving fail (a panic on the proving path, forward/proving divergence, or proving cycles or memory not bounded by charged resources). The operator recovers by re-sequencing (dropping or force-reverting the tx, or splitting the block), so the impact is a forced reorg, not a halted chain or a verification-key change.
- **Medium, undocumented deviation from EVM (Osaka) behavior,** excluding divergences documented in `docs/execution_environments/evm.md` and `docs/not-a-bug.md`. A deviation that arises only from operator-controlled inputs (e.g. an operator-supplied coinbase or other `BlockContext` value) is not a finding. A precompile that accepts a forged signature or proof (`ecrecover`, P256, the pairing checks) is rated by what contracts relying on it can lose, up to Critical.

## Invariants

1. Forward (64-bit host) and proving (32-bit RISC-V) runs are identical: same oracle queries in the same order, same results, resource charges, outputs and commitments. `usize` width, oracle word packing (`UsizeSerializable`), pointer sizes and `as` casts must not change results.
2. Oracle data is untrusted: the operator can answer anything. Its correctness may be assumed only in liveness arguments, since a lying oracle can at most stop the operator proving its own block. Wherever safety depends on an answer (storage reads and tree proofs, preimages, arithmetic and field hints for crypto primitives, blob KZG commitments), the program itself must constrain it, by recomputing it or checking a hash, proof or hint relation, so that a lie cannot yield a valid proof. Operator choices the STF explicitly permits (e.g. `L1TxOperatorDecision`) need only be constrained to the permitted set.
3. A panic is a liveness issue, so it matters only when an attacker can trigger it. No panic (`unwrap`, `expect`, `unreachable!`, indexing) may be reachable from attacker-controlled content: tx bytes, calldata, bytecode, L1 tx data, or user-written state, even when that content reaches the STF through the oracle. A panic that needs abnormal values in operator-only inputs (e.g. `BlockContext` fields such as the base fee) is operator self-DoS, not a finding.
4. Proving cost is bounded by charged gas and native resources. Charging uses only block-start facts, rollback-aware cache metadata and cache values, never cache-entry presence.
5. No path credits base token except the documented ones (L1 tx value is taken from the treasury). L2→L1 logs and messages are emitted only together with the state change they attest to. A revert rolls back every side effect of the reverted frame or tx together: state, transient storage, events, L2→L1 logs, and the values system hooks record for the batch output (interop roots, settlement-layer chain id).
6. Serialization, hashing, state layout, resource accounting and oracle-query semantics are protocol: changing them is a protocol change.
7. EVM equivalence: EVM bytecode behaves as on Ethereum Osaka (opcodes, gas costs, precompiles, call/create/revert semantics, state changes). The only exceptions are the divergences documented in `docs/execution_environments/evm.md` and `docs/not-a-bug.md`, extra charges for pubdata and native resources (`docs/double_resource_accounting.md`), and deviations that arise only from operator-controlled inputs.
8. Values that reach the batch output through system hooks enter it exactly once, in processing order, and only from their system contract: interop roots only from `InteropRootAdded` events of `L2InteropRootStorage`, the settlement-layer chain id only from `SystemContext`. Every interop root the chain can use enters `interop_roots_rolling_hash`.
9. Each tx has one accepted encoding and one hash. The RLP and ABI parsers reject non-canonical lengths and integers, trailing bytes and out-of-range field values, and the tx hash and the priority operation hash match what the server and L1 compute.
10. `unsafe` code (allocators, aligned buffers, oracle and delegation interfaces, crypto) has no undefined behaviour on any input. UB is rated by its effect; UB that can make the forward and proving runs differ is at least the Medium unprovable impact.

## L1 (priority) transactions

`l1_tx_filtering_enabled` is on for every production chain. A priority tx that cannot be executed or proven can be dropped from the block or force-failed (force-reverted) by the operator instead of halting the chain, so an "unprovable L1 tx" finding is a forced reorg like any other unprovable execution (Medium). A failure in the processing that a force-reverted priority tx still goes through cannot be avoided this way: that is the High chain-halt impact. The filtering paths themselves must hold:

- **Force-revert path:** runs for every priority tx, whatever its body: decoding, value mint, full-gas-limit charge, refund of the remainder, failure result log. It must be panic-free and provable. The result log must be correct, because L1 relies on it to release failed deposits.
- **`RejectedAfterExecution`:** rolls the body back completely.
- **Decision replay:** proving replays the decision from the oracle, and it must apply at exactly the same point as in sequencing.
- **Upgrade txs:** never filtered, so an unprovable upgrade tx still halts the chain. The content of an upgrade tx is controlled by the operator, not by an attacker, so the scope is limited to bugs in the upgrade tx flow itself.
- **Priority operations hash:** every processed priority tx, force-reverted ones included, enters `priority_operations_hash` exactly once, in processing order.

## Out of scope

- Ethereum STF / runner paths (`basic_bootloader/src/bootloader/transaction_flow/ethereum/`, `basic_bootloader/src/bootloader/block_flow/ethereum/`, `basic_system/src/system_implementation/ethereum_storage_model/`), and anything reachable only without the `production` feature set (`for_tests`, `eth_runner`, `evm_tester`).
- Operator discretion: censorship (including force-reverting priority txs), ordering, inclusion, liveness. Paths reachable only by privileged or governance addresses.
- Incorrect third-party oracle data, economic or governance attacks, Sybil attacks.
- Timing side channels and constant-time issues: the STF processes only public data and holds no secrets.
- Prover internals (witness generation, GPU code) beyond the ZKsync OS program itself.
- Behavior documented in `docs/not-a-bug.md` and the divergences listed in `docs/execution_environments/evm.md`.

## Components that matter most / least

Highest priority (they decide what is proven and what L1 accepts):

- `basic_bootloader/src/bootloader/transaction/` and `transaction_flow/`: transaction parsing and hashing,
  validation, EIP-7702, fee charging and refunds (`gas_helpers.rs`, `refund_calculation.rs`), and L1 and upgrade
  transaction processing with the operator's filtering decision (`zk/process_l1_transaction.rs`).
- `basic_bootloader/src/bootloader/block_flow/zk/`: block metadata, batch data, pubdata, the DA commitment, the L2->L1
  logs tree and the public input (`post_tx_op/`).
- `basic_system/src/system_implementation/`: the flat storage model, its caches and their rollback, the charging of IO,
  and the interop roots recorded for the batch.
- `system_hooks/`: the caller checks of every call hook, the event hooks, base-token minting, and the precompiles.
- `evm_interpreter/`: opcode semantics, gas and native costs, call, create and revert, and memory and returndata
  bounds.
- `zk_ee/`, `callable_oracles/`, `oracle_provider/`, `proof_running_system/`, `zksync_os/`: oracle queries and how the
  guest checks every answer, word packing, and the guest's allocator and memory limits.
- `supporting_crates/` and the primitives in `airbender-crypto` that precompiles and signature checks call.
- `forward_system/` built with `production`, including call simulation.

Lower priority: `api/`, `storage_models/`, `cycle_marker/`.

Out of scope: `tests/` (the rig, instances, fuzzer, EVM tester, `eth_runner`), `zksync_os_runner/` (runs the guest
for tests), `scripts/`, `bench_scripts/`, `coverage_scripts/`, `circuit_test_program/`, `docs/` and `audits/`, and the
Ethereum STF paths named under "Out of scope" above.

## How to exercise it

Times below are for the scan's 2 CPUs and 8 GB.

- The image is built as CI builds it. The guests are in `zksync_os/dist/{for_tests,singleblock_batch,multiblock_batch}/`,
  every default-member test binary is built in the release profile, and `CARGO_NET_OFFLINE=true` is set. Keep the
  environment as it is (`CARGO_PROFILE_RELEASE_DEBUG=false` included), or cargo rebuilds everything.
- Run tests from the repository root without `-p`, and select them by name: `cargo test --release <name filter>`, for
  example `cargo test --release execution_outcomes::invalid_opcode`. That reuses the build and takes seconds; the
  whole suite, proving run included, takes about a minute. `-p
  <crate>` resolves features for that crate alone and first recompiles about 180 crates (3 to 6 minutes).
- By default the test rig runs only the forward run. With `ZKSYNC_RISC_V_RUN=true` it also runs each block through the
  `for_tests` guest on the RISC-V transpiler and checks that both runs agree, state diffs included. Use it for every
  finding about the proving run.
- `ZKSYNC_REVM_CONSISTENCY_CHECK=true ZKSYNC_RISC_V_RUN=false` replays each block in REVM and fails on any state
  divergence: a quick check of an EVM-equivalence claim.
- A proof of concept is an instance test under `tests/instances/<suite>/src/` built with `TestingFramework`. Read
  `tests/instances/TESTING.md` first; `tests/instances/evm/src/execution_outcomes.rs` is a small example. Adding one
  recompiles only that suite (about a minute). To play the operator in the proving run, inject a lying oracle with
  `TestingFramework::with_custom_oracle_factory`, as `tests/instances/unit/src/malicious_oracle.rs` does.
- After changing a crate the guest links (`basic_bootloader`, `basic_system`, `evm_interpreter`, `system_hooks`,
  `zk_ee`, ...), rebuild the guest before a proving run: `cd zksync_os && ./dump_bin.sh --type for-tests` (under a
  minute). Otherwise the proving run executes the old code and differs from the forward run. The next `cargo test
  --release` relinks every test binary that depends on the changed crate: about 8 minutes, with a peak of about 5 GB.
- The sources of the git dependencies, `airbender-crypto` and Airbender included, are under
  `/usr/local/cargo/git/checkouts/`.
- Not available offline: the Ethereum execution-spec fixtures for `tests/evm_tester`, the fuzzer (`tests/fuzzer`),
  `eth_runner` runs against real blocks, and real proving (`e2e_proving`).
- The build leaves the tree identical to HEAD, and the tests write nothing tracked: `git status` shows only your
  changes.

## How we rate severity

- Critical, High and Medium: the impacts under "Impacts" above, read together with "L1 (priority) transactions" and
  "Out of scope".
- Medium: work in call simulation (`eth_call`, gas estimation) or tracing that the capped gas does not bound, so one
  request can exhaust the RPC node.
- Low: a real defect with none of those impacts, for example a wrong result of call simulation or tracing that no
  committed block depends on.
- Not a finding: anything under "Out of scope" above, operator self-DoS (a panic or failure that needs abnormal values
  in operator-only inputs such as `BlockContext`), and behaviour that only a non-production feature enables.

## How we would like reports and patches

- One root cause per report. The reproducer is an instance test under `tests/instances/` that uses
  `TestingFramework` and runs offline with the commands above; name its file and test, and say whether it fails in
  the forward run, the proving run (`ZKSYNC_RISC_V_RUN=true`), or both.
- State the attacker (L2 transaction sender, contract deployer, L1 priority transaction requester, or the operator
  answering oracle queries in the proving run) and what the attack needs.
- For "invalid executions provable", name the oracle query, the false answer and the check that lets it through. For
  "valid executions unprovable", show the proving run failing or diverging from the forward run. For the High chain
  halt, argue why dropping, force-reverting or splitting cannot avoid the failure, as "Impacts" asks.
- Keep patches minimal and follow the panic and error policy in `AGENTS.md`: no `unwrap`, `expect`, `unreachable!` or
  indexing on paths that untrusted input reaches; typed errors; exhaustive matches. Keep the forward and proving runs
  identical. A change to serialization, hashing, state layout, resource accounting or oracle-query semantics is a
  protocol change: say so in the patch. Format with `cargo fmt` and add or adjust an instance test.

## Anything to leave alone

- Findings already in `audits/`.
- Behaviour described in `docs/not-a-bug.md` and the divergences in `docs/execution_environments/evm.md`.
- Anything that needs a feature outside the production set: `for_tests` (which adds EIP-4844 transactions to the test
  guest), `eth_runner`, `eth_stf`, `evm_tester`, `fri_precompile`, `disable_system_contracts`, `prevrandao`,
  `burn_base_fee`, `benchmarking`. A reproducer must not depend on what they add.
- Proving performance and gas optimizations that keep proving cost within what is charged (invariant 4), style, and
  documentation.
