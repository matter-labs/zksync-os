use super::*;
use core::fmt::Write;
use core::ops::Range;
use errors::EvmSubsystemError;
use native_resource_constants::STEP_NATIVE_COST;
use ruint::aliases::B160;
use zk_ee::common_structs::system_hooks::HooksStorage;
use zk_ee::memory::ArrayBuilder;
use zk_ee::system::tracer::evm_tracer::EvmTracer;
use zk_ee::system::tracer::Tracer;
use zk_ee::system::Ergs;
use zk_ee::system::{
    logger::Logger, CallModifier, CompletedExecution, EthereumLikeTypes,
    ExecutionEnvironmentPreemptionPoint, ExternalCallRequest, ReturnValues,
};
use zk_ee::system::{CallResult, IOSubsystemExt, SystemFunctions};
use zk_ee::system_log;
use zk_ee::types_config::SystemIOTypesConfig;
use zk_ee::utils::cheap_clone::CheapCloneRiscV;

impl<'ee, S: EthereumLikeTypes> Interpreter<'ee, S> {
    /// Keeps executing instructions (steps) from the system, until it hits a yield point -
    /// either due to some error, or return, or when trying to call a different contract
    /// or create one.
    pub fn execute_till_yield_point<'a>(
        &'a mut self,
        system: &mut System<S>,
        hooks: &mut HooksStorage<S, S::Allocator>,
        tracer: &mut impl Tracer<S>,
    ) -> Result<ExecutionEnvironmentPreemptionPoint<'a, S>, EvmSubsystemError>
    where
        S::IO: IOSubsystemExt,
    {
        let mut external_call = None;
        let exit_code = self.run(system, hooks, &mut external_call, tracer)?;

        if let ExitCode::FatalError(e) = exit_code {
            return Err(e);
        }

        if let Some(call) = external_call {
            assert!(exit_code == ExitCode::ExternalCall);
            let (current_heap, next_heap) = self.heap.freeze();

            let external_call_request = {
                let EVMCallRequest {
                    ergs_to_pass,
                    call_value,
                    destination_address,
                    input_data,
                    modifier,
                    full_caller_resources,
                } = call;
                ExternalCallRequest {
                    available_resources: full_caller_resources,
                    ergs_to_pass,
                    caller: self.address,
                    callee: destination_address,
                    callers_caller: self.caller,
                    modifier,
                    input: &current_heap[input_data],
                    nominal_token_value: call_value,
                    call_scratch_space: None,
                }
            };

            return Ok(ExecutionEnvironmentPreemptionPoint::CallRequest {
                heap: next_heap,
                request: external_call_request,
            });
        }

        self.create_immediate_return_state(system, exit_code, tracer)
    }
}

pub struct EVMCallRequest<S: EthereumLikeTypes> {
    pub ergs_to_pass: Ergs,
    pub call_value: <S::IOTypes as SystemIOTypesConfig>::NominalTokenValue,
    pub destination_address: <S::IOTypes as SystemIOTypesConfig>::Address,
    pub input_data: Range<usize>,
    pub modifier: CallModifier,
    pub full_caller_resources: S::Resources,
}

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum CallScheme {
    /// `CALL`
    Call,
    /// `CALLCODE`
    CallCode,
    /// `DELEGATECALL`
    DelegateCall,
    /// `STATICCALL`
    StaticCall,
}

impl<'ee, S: EthereumLikeTypes> Interpreter<'ee, S> {
    pub(crate) const PRINT_OPCODES: bool = false;

    #[allow(dead_code)]
    pub(crate) fn stack_debug_print(&self, logger: &mut impl Logger) {
        self.stack.print_stack_content(logger);
    }

    #[inline]
    pub(crate) fn get_bytecode_unchecked(&self, offset: usize) -> u8 {
        self.bytecode
            .get(offset)
            .copied()
            .unwrap_or(crate::opcodes::STOP)
    }

    pub fn run<T: Tracer<S>>(
        &mut self,
        system: &mut System<S>,
        hooks: &mut HooksStorage<S, S::Allocator>,
        external_call_dest: &mut Option<EVMCallRequest<S>>,
        tracer: &mut T,
    ) -> Result<ExitCode, EvmSubsystemError>
    where
        S::IO: IOSubsystemExt,
    {
        use core::any::TypeId;
        use zk_ee::reference_implementations::{BaseResources, DecreasingNative};

        let mut cycles = 0;
        let fast = cfg!(all(target_arch = "riscv64", not(feature = "cycle_marker")))
            && T::SKIP_EVM_STEPS
            && !Self::PRINT_OPCODES;
        // A sum of charges is equivalent to individual debits only for
        // additive resources with no per-operation effects.
        let fuse =
            fast && TypeId::of::<S::Resources>() == TypeId::of::<BaseResources<DecreasingNative>>();
        let result = 'run: loop {
            let opcode = 'fetch: {
                if !fuse {
                    break 'fetch self.get_bytecode_unchecked(self.instruction_pointer);
                }
                // The threaded path omits the diagnostic instruction count.
                #[cfg(all(target_arch = "riscv64", target_os = "none"))]
                if TypeId::of::<S::Logger>() == TypeId::of::<zk_ee::system::NullLogger>() {
                    break 'fetch self.stack.threaded(
                        &mut self.gas.resources,
                        self.bytecode,
                        &mut self.instruction_pointer,
                        &self.bytecode_preprocessing,
                        &mut self.heap,
                    );
                }
                let mut sequence = Sequence {
                    stack: &mut self.stack,
                    resources: &mut self.gas.resources,
                    code: self.bytecode,
                    pc: self.instruction_pointer,
                };
                let opcode = sequence.run_stack(&mut cycles, |dest| {
                    self.bytecode_preprocessing.is_valid_jumpdest(dest)
                });
                self.instruction_pointer = sequence.pc;
                opcode
            };

            match crate::opcodes::OpCode::try_from_u8(opcode) {
                Some(op) => {
                    if Self::PRINT_OPCODES {
                        system_log!(system, "Executing {op}");
                    }
                }
                None => {
                    system_log!(system, "Unknown opcode = 0x{opcode:02x}\n");
                }
            }

            tracer.evm_tracer().before_evm_interpreter_execution_step(
                opcode,
                &InterpreterExternal::new_from(&self, system),
            );

            self.instruction_pointer += 1;
            cycle_marker::opcode_start!();
            // On untraced RV64, branch directly to the next step so the
            // handler's exit value need not spill across the dispatch join.
            macro_rules! dispatch {
                ($($pattern:pat => $handler:expr,)+) => {
                    match opcode {
                        $($pattern => {
                            let result: InstructionResult = $handler;
                            if fast {
                                cycles += 1;
                                match result {
                                    Ok(()) => continue 'run,
                                    Err(reason) => break 'run reason,
                                }
                            }
                            result
                        },)+
                    }
                };
            }
            let result = match self.gas.spend_gas_and_native(0, STEP_NATIVE_COST) {
                Err(reason) => Err(reason),
                Ok(()) => dispatch! {
                    opcodes::CREATE => self.create::<false>(system, external_call_dest, tracer),
                    opcodes::CREATE2 => self.create::<true>(system, external_call_dest, tracer),
                    opcodes::CALL => self.call(external_call_dest),
                    opcodes::CALLCODE => self.call_code(external_call_dest),
                    opcodes::DELEGATECALL => self.delegate_call(external_call_dest),
                    opcodes::STATICCALL => self.static_call(external_call_dest),
                    opcodes::STOP => Err(ExitCode::Stop),
                    opcodes::ADD => self.wrapped_add(),
                    opcodes::MUL => self.wrapping_mul(),
                    opcodes::SUB => self.wrapping_sub(),
                    opcodes::DIV => self.div(system),
                    opcodes::SDIV => self.sdiv(system),
                    opcodes::MOD => self.rem(system),
                    opcodes::SMOD => self.smod(system),
                    opcodes::ADDMOD => self.addmod(system),
                    opcodes::MULMOD => self.mulmod(system),
                    opcodes::EXP => self.eval_exp(),
                    opcodes::SIGNEXTEND => self.sign_extend(),
                    opcodes::LT => self.lt(),
                    opcodes::GT => self.gt(),
                    opcodes::SLT => self.slt(),
                    opcodes::SGT => self.sgt(),
                    opcodes::EQ => self.eq(),
                    opcodes::ISZERO => self.iszero(),
                    opcodes::AND => self.bitand(),
                    opcodes::OR => self.bitor(),
                    opcodes::XOR => self.bitxor(),
                    opcodes::NOT => self.not(),
                    opcodes::BYTE => self.byte(),
                    opcodes::SHL => self.shl(),
                    opcodes::SHR => self.shr(),
                    opcodes::SAR => self.sar(),
                    opcodes::CLZ => self.clz(),
                    opcodes::SHA3 => self.sha3(system),
                    opcodes::ADDRESS => self.address(),
                    opcodes::BALANCE => self.balance(system),
                    opcodes::SELFBALANCE => self.selfbalance(system),
                    opcodes::CODESIZE => self.codesize(),
                    opcodes::CODECOPY => self.codecopy(system),
                    opcodes::CALLDATALOAD => self.calldataload(system),
                    opcodes::CALLDATASIZE => self.calldatasize(),
                    opcodes::CALLDATACOPY => self.calldatacopy(system),
                    opcodes::POP => self.pop(),
                    opcodes::MLOAD => self.mload(system),
                    opcodes::MSTORE => self.mstore(system),
                    opcodes::MSTORE8 => self.mstore8(system),
                    opcodes::JUMP => self.jump(),
                    opcodes::JUMPI => self.jumpi(),
                    opcodes::PC => self.pc(),
                    opcodes::MSIZE => self.msize(),
                    opcodes::JUMPDEST => self.jumpdest(),
                    opcodes::PUSH0 => self.push0(),
                    opcodes::PUSH1 => self.push1(),
                    opcodes::PUSH2 => self.push2(),
                    opcodes::PUSH3 => self.push_small::<3>(),
                    opcodes::PUSH4 => self.push_small::<4>(),
                    opcodes::PUSH5 => self.push_small::<5>(),
                    opcodes::PUSH6 => self.push_small::<6>(),
                    opcodes::PUSH7 => self.push_small::<7>(),
                    opcodes::PUSH8 => self.push_small::<8>(),
                    opcodes::PUSH9 => self.push::<9>(),
                    opcodes::PUSH10 => self.push::<10>(),
                    opcodes::PUSH11 => self.push::<11>(),
                    opcodes::PUSH12 => self.push::<12>(),
                    opcodes::PUSH13 => self.push::<13>(),
                    opcodes::PUSH14 => self.push::<14>(),
                    opcodes::PUSH15 => self.push::<15>(),
                    opcodes::PUSH16 => self.push::<16>(),
                    opcodes::PUSH17 => self.push::<17>(),
                    opcodes::PUSH18 => self.push::<18>(),
                    opcodes::PUSH19 => self.push::<19>(),
                    opcodes::PUSH20 => self.push::<20>(),
                    opcodes::PUSH21 => self.push::<21>(),
                    opcodes::PUSH22 => self.push::<22>(),
                    opcodes::PUSH23 => self.push::<23>(),
                    opcodes::PUSH24 => self.push::<24>(),
                    opcodes::PUSH25 => self.push::<25>(),
                    opcodes::PUSH26 => self.push::<26>(),
                    opcodes::PUSH27 => self.push::<27>(),
                    opcodes::PUSH28 => self.push::<28>(),
                    opcodes::PUSH29 => self.push::<29>(),
                    opcodes::PUSH30 => self.push::<30>(),
                    opcodes::PUSH31 => self.push::<31>(),
                    opcodes::PUSH32 => self.push::<32>(),
                    opcodes::DUP1 => self.dup::<1>(),
                    opcodes::DUP2 => self.dup::<2>(),
                    opcodes::DUP3 => self.dup::<3>(),
                    opcodes::DUP4 => self.dup::<4>(),
                    opcodes::DUP5 => self.dup::<5>(),
                    opcodes::DUP6 => self.dup::<6>(),
                    opcodes::DUP7 => self.dup::<7>(),
                    opcodes::DUP8 => self.dup::<8>(),
                    opcodes::DUP9 => self.dup::<9>(),
                    opcodes::DUP10 => self.dup::<10>(),
                    opcodes::DUP11 => self.dup::<11>(),
                    opcodes::DUP12 => self.dup::<12>(),
                    opcodes::DUP13 => self.dup::<13>(),
                    opcodes::DUP14 => self.dup::<14>(),
                    opcodes::DUP15 => self.dup::<15>(),
                    opcodes::DUP16 => self.dup::<16>(),

                    opcodes::SWAP1 => self.swap::<1>(),
                    opcodes::SWAP2 => self.swap::<2>(),
                    opcodes::SWAP3 => self.swap::<3>(),
                    opcodes::SWAP4 => self.swap::<4>(),
                    opcodes::SWAP5 => self.swap::<5>(),
                    opcodes::SWAP6 => self.swap::<6>(),
                    opcodes::SWAP7 => self.swap::<7>(),
                    opcodes::SWAP8 => self.swap::<8>(),
                    opcodes::SWAP9 => self.swap::<9>(),
                    opcodes::SWAP10 => self.swap::<10>(),
                    opcodes::SWAP11 => self.swap::<11>(),
                    opcodes::SWAP12 => self.swap::<12>(),
                    opcodes::SWAP13 => self.swap::<13>(),
                    opcodes::SWAP14 => self.swap::<14>(),
                    opcodes::SWAP15 => self.swap::<15>(),
                    opcodes::SWAP16 => self.swap::<16>(),

                    opcodes::RETURN => self.ret(),
                    opcodes::REVERT => self.revert(),
                    opcodes::INVALID => Err(EvmError::InvalidOpcode(opcodes::INVALID).into()),
                    opcodes::BASEFEE => self.basefee(system),
                    opcodes::ORIGIN => self.origin(system),
                    opcodes::CALLER => self.caller(),
                    opcodes::CALLVALUE => self.callvalue(),
                    opcodes::GASPRICE => self.gasprice(system),
                    opcodes::EXTCODESIZE => self.extcodesize(system),
                    opcodes::EXTCODEHASH => self.extcodehash(system),
                    opcodes::EXTCODECOPY => self.extcodecopy(system),
                    opcodes::RETURNDATASIZE => self.returndatasize(),
                    opcodes::RETURNDATACOPY => self.returndatacopy(),
                    opcodes::BLOCKHASH => self.blockhash(system),
                    opcodes::COINBASE => self.coinbase(system),
                    opcodes::TIMESTAMP => self.timestamp(system),
                    opcodes::NUMBER => self.number(system),
                    opcodes::DIFFICULTY => self.difficulty(system),
                    opcodes::GASLIMIT => self.gaslimit(system),
                    opcodes::SLOAD => self.sload(system, tracer),
                    opcodes::SSTORE => self.sstore(system, tracer),
                    opcodes::TLOAD => self.tload(system, tracer),
                    opcodes::TSTORE => self.tstore(system, tracer),
                    opcodes::MCOPY => self.mcopy(),
                    opcodes::GAS => self.gas(),
                    opcodes::LOG0 => self.log::<0>(system, hooks, tracer),
                    opcodes::LOG1 => self.log::<1>(system, hooks, tracer),
                    opcodes::LOG2 => self.log::<2>(system, hooks, tracer),
                    opcodes::LOG3 => self.log::<3>(system, hooks, tracer),
                    opcodes::LOG4 => self.log::<4>(system, hooks, tracer),
                    opcodes::SELFDESTRUCT => self.selfdestruct(system, tracer),
                    opcodes::CHAINID => self.chainid(system),
                    opcodes::BLOBHASH => self.blobhash(system),
                    opcodes::BLOBBASEFEE => self.blobbasefee(system),
                    x => Err(EvmError::InvalidOpcode(x).into()),
                },
            };
            cycle_marker::opcode_end!(
                crate::opcodes::OPCODE_JUMPMAP[opcode as usize].unwrap_or("UNKNOWN")
            );

            tracer.evm_tracer().after_evm_interpreter_execution_step(
                opcode,
                &InterpreterExternal::new_from(&self, system),
            );

            if Self::PRINT_OPCODES {
                let _ = system.get_logger().write_str("\n");
            }

            cycles += 1;

            if let Err(r) = result {
                break r;
            }
        };

        system_log!(
            system,
            "Instructions executed = {}\nFinal instruction result = {:?}\n",
            cycles,
            &result
        );

        Ok(result)
    }

    pub(crate) fn create_immediate_return_state<'a>(
        &'a mut self,
        system: &mut System<S>,
        exit_code: ExitCode,
        tracer: &mut impl Tracer<S>,
    ) -> Result<ExecutionEnvironmentPreemptionPoint<'a, S>, EvmSubsystemError>
    where
        S::IO: IOSubsystemExt,
    {
        let mut return_values = ReturnValues::empty();
        // Set returndata if exit code is Return or Revert
        match exit_code {
            ExitCode::Return | ExitCode::EvmError(EvmError::Revert) => {
                return_values.returndata = &self.heap[self.returndata_location.clone()];
            }
            ExitCode::Stop | ExitCode::SelfDestruct | ExitCode::EvmError(_) => (),
            ExitCode::FatalError(e) => return Err(e),
            ExitCode::ExternalCall => {
                return Err(internal_error!("Invalid exit code passed").into())
            }
        };

        if let ExitCode::EvmError(evm_error) = exit_code {
            if evm_error != EvmError::Revert {
                // Spend all remaining resources on EVM error
                self.gas.consume_all_gas();
                // Clear returndata
                return_values.returndata = &[];
            }
            tracer
                .evm_tracer()
                .on_opcode_error(&evm_error, &InterpreterExternal::new_from(&self, system));
            return Ok(ExecutionEnvironmentPreemptionPoint::End(
                CompletedExecution {
                    resources_returned: self.gas.take_resources(),
                    result: CallResult::Failed { return_values },
                },
            ));
        };

        let result = if self.is_constructor {
            let deployed_code = return_values.returndata;
            let mut error_after_constructor = None;
            if deployed_code.len() > MAX_CODE_SIZE {
                // EIP-170: reject code of length > 24576.
                error_after_constructor = Some(EvmError::CreateContractSizeLimit)
            } else if !deployed_code.is_empty() && deployed_code[0] == 0xEF {
                // EIP-3541: reject code starting with 0xEF.
                error_after_constructor = Some(EvmError::CreateContractStartingWithEF);
            } else {
                match system.deploy_bytecode(
                    THIS_EE_TYPE,
                    self.gas.resources_mut(),
                    &self.address,
                    deployed_code,
                ) {
                    Ok((
                        actual_deployed_bytecode,
                        internal_bytecode_hash,
                        observable_bytecode_len,
                    )) => {
                        system_log!(
                            system,
                            "Successfully deployed contract at {:?} \n",
                            self.address
                        );

                        tracer.on_bytecode_change(
                            THIS_EE_TYPE,
                            self.address,
                            Some(actual_deployed_bytecode),
                            internal_bytecode_hash,
                            observable_bytecode_len,
                        );
                    }
                    Err(SystemError::LeafRuntime(RuntimeError::OutOfErgs(_))) => {
                        error_after_constructor = Some(EvmError::CodeStoreOutOfGas);
                    }
                    Err(SystemError::LeafRuntime(RuntimeError::FatalRuntimeError(e))) => {
                        return Err(RuntimeError::FatalRuntimeError(e).into())
                    }
                    Err(SystemError::LeafDefect(e)) => return Err(e.into()),
                }
            }

            if let Some(error) = error_after_constructor {
                // Spend all remaining resources
                self.gas.consume_all_gas();

                tracer
                    .evm_tracer()
                    .on_opcode_error(&error, &InterpreterExternal::new_from(&self, system));

                CallResult::Failed {
                    return_values: ReturnValues::empty(),
                }
            } else {
                CallResult::Successful {
                    return_values: ReturnValues::empty(),
                }
            }
        } else {
            CallResult::Successful { return_values }
        };

        Ok(ExecutionEnvironmentPreemptionPoint::End(
            CompletedExecution {
                resources_returned: self.gas.take_resources(),
                result,
            },
        ))
    }

    pub(crate) fn copy_returndata_to_heap(
        &mut self,
        returndata_region: &'ee [u8],
    ) -> Result<(), ExitCode> {
        if !self.returndata_location.is_empty() {
            let to_copy = core::cmp::min(returndata_region.len(), self.returndata_location.len());
            if to_copy > 0 {
                let (_, native_cost) = gas::gas_utils::copy_cost(to_copy as u64)?;
                self.gas.spend_gas_and_native(0, native_cost)?;
                unsafe {
                    let src = returndata_region.as_ptr();
                    let dst = self.heap.as_mut_ptr().add(self.returndata_location.start);
                    core::ptr::copy_nonoverlapping(src, dst, to_copy);
                }
            }
        }

        self.returndata = returndata_region;
        Ok(())
    }

    pub fn derive_address_for_deployment_create(
        _resources: &mut <S as SystemTypes>::Resources,
        deployer_address: &<S::IOTypes as SystemIOTypesConfig>::Address,
        deployer_nonce: u64,
    ) -> Result<<S::IOTypes as SystemIOTypesConfig>::Address, EvmSubsystemError> {
        use crypto::sha3::Keccak256;
        use crypto::MiniDigest;
        let mut buffer = [0u8; crate::utils::MAX_CREATE_RLP_ENCODING_LEN];
        let encoding_it = crate::utils::create_quasi_rlp(deployer_address, deployer_nonce);
        let encoding_len = ExactSizeIterator::len(&encoding_it);
        for (dst, src) in buffer.iter_mut().zip(encoding_it) {
            *dst = src;
        }
        let new_address = Keccak256::digest(&buffer[..encoding_len]);
        let new_address =
            B160::try_from_be_slice(&new_address.as_slice()[12..]).expect("must create address");

        Ok(new_address)
    }

    pub fn derive_address_for_deployment_create2(
        system: &mut System<S>,
        resources: &mut <S as SystemTypes>::Resources,
        salt: &U256,
        deployer_address: &<S::IOTypes as SystemIOTypesConfig>::Address,
        deployment_code: &[u8],
    ) -> Result<<S::IOTypes as SystemIOTypesConfig>::Address, EvmSubsystemError> {
        use crypto::sha3::Keccak256;
        use crypto::MiniDigest;
        // we need to compute address based on the hash of the code and salt
        let mut initcode_hash = ArrayBuilder::default();
        resources
            .with_infinite_ergs(|inf_resources| {
                S::SystemFunctions::keccak256(
                    deployment_code,
                    &mut initcode_hash,
                    inf_resources,
                    system.get_allocator(),
                )
            })
            .map_err(|e| -> EvmSubsystemError {
                match e.root_cause() {
                    RootCause::Runtime(e @ RuntimeError::FatalRuntimeError(_)) => {
                        e.clone_or_copy().into()
                    }
                    _ => internal_error!("Keccak in create2 cannot fail").into(),
                }
            })?;
        let initcode_hash = Bytes32::from_array(initcode_hash.build());

        let mut create2_buffer = [0xffu8; 1 + 20 + 32 + 32];
        create2_buffer[1..(1 + 20)]
            .copy_from_slice(&deployer_address.to_be_bytes::<{ B160::BYTES }>());
        create2_buffer[(1 + 20)..(1 + 20 + 32)].copy_from_slice(&salt.to_be_bytes());
        create2_buffer[(1 + 20 + 32)..(1 + 20 + 32 + 32)]
            .copy_from_slice(initcode_hash.as_u8_array_ref());

        let new_address = Keccak256::digest(&create2_buffer);
        let new_address =
            B160::try_from_be_slice(&new_address.as_slice()[12..]).expect("must create address");

        Ok(new_address)
    }
}

#[inline(always)]
fn try_charge_sequence<R: zk_ee::system::Resources>(
    resources: &mut R,
    gas: u64,
    native: u64,
) -> bool {
    use zk_ee::system::Computational;
    let fee = R::from_ergs_and_native(
        Ergs(gas * ERGS_PER_GAS),
        Computational::from_computational(native),
    );
    if !resources.has_enough(&fee) {
        return false;
    }
    resources.charge_unchecked(&fee);
    true
}

struct Sequence<'a, A: Allocator, R: zk_ee::system::Resources> {
    stack: &'a mut EvmStack<A>,
    resources: &'a mut R,
    code: &'a [u8],
    pc: usize,
}

impl<A: Allocator, R: zk_ee::system::Resources> Sequence<'_, A, R> {
    // Keep the cursor local while operating only on the operand stack.
    // On a miss leave its first opcode and both balances untouched.
    #[inline(always)]
    fn run_stack(&mut self, cycles: &mut i32, valid: impl Fn(usize) -> bool) -> u8 {
        use native_resource_constants::*;
        use zk_ee::system::evm::EvmStackInterface;
        loop {
            let op = self.code.get(self.pc).copied().unwrap_or(opcodes::STOP);
            let depth = self.stack.len();
            self.pc += 1;
            macro_rules! pay {
                ($gas:expr, $cost:expr) => {
                    if !try_charge_sequence(self.resources, $gas, STEP_NATIVE_COST + $cost) {
                        self.pc -= 1;
                        return op;
                    }
                };
            }
            match op {
                opcodes::DUP1..=opcodes::DUP16
                    if depth < STACK_SIZE && depth > usize::from(op - opcodes::DUP1) =>
                {
                    pay!(gas_constants::VERYLOW, DUP_NATIVE_COST);
                    self.stack.dup(usize::from(op - opcodes::DUP1) + 1).unwrap();
                }
                opcodes::SWAP1..=opcodes::SWAP16
                    if depth > usize::from(op - opcodes::SWAP1) + 1 =>
                {
                    pay!(gas_constants::VERYLOW, SWAP_NATIVE_COST);
                    self.stack
                        .swap(usize::from(op - opcodes::SWAP1) + 1)
                        .unwrap();
                }
                opcodes::PUSH0 if depth < STACK_SIZE => {
                    pay!(gas_constants::BASE, PUSH0_NATIVE_COST);
                    self.stack.push_zero().unwrap();
                }
                opcodes::PUSH1 if depth < STACK_SIZE && self.pc < self.code.len() => {
                    if !self.try_push_immediate(cycles) {
                        pay!(gas_constants::VERYLOW, PUSH_NATIVE_COSTS[1]);
                        self.stack.push_u64(u64::from(self.code[self.pc])).unwrap();
                        self.pc += 1;
                    }
                }
                opcodes::PUSH2 if depth < STACK_SIZE && self.pc + 1 < self.code.len() => {
                    if !self.try_push_jump(cycles, &valid) {
                        pay!(gas_constants::VERYLOW, PUSH_NATIVE_COSTS[2]);
                        let x = u16::from_be_bytes([self.code[self.pc], self.code[self.pc + 1]]);
                        self.stack.push_u64(u64::from(x)).unwrap();
                        self.pc += 2;
                    }
                }
                opcodes::JUMPDEST => {
                    pay!(gas_constants::JUMPDEST, JUMPDEST_NATIVE_COST);
                }
                opcodes::POP if depth > 0 => {
                    if !self.try_pop_pair(cycles) {
                        pay!(gas_constants::BASE, POP_NATIVE_COST);
                        self.stack.pop_and_ignore().unwrap();
                    }
                }
                opcodes::EQ | opcodes::LT | opcodes::GT if depth >= 2 => {
                    let cost = match op {
                        opcodes::EQ => EQ_NATIVE_COST,
                        opcodes::LT => LT_NATIVE_COST,
                        _ => GT_NATIVE_COST,
                    };
                    pay!(gas_constants::VERYLOW, cost);
                    let (a, b) = self.stack.pop_1_and_peek_mut().unwrap();
                    let test = match op {
                        opcodes::EQ => a == b,
                        opcodes::LT => a < b,
                        _ => a > b,
                    };
                    *b = U256::from(u64::from(test));
                }
                opcodes::JUMP if depth > 0 => {
                    let Some(dest) = self.stack.peek_n(0).unwrap().try_to_usize() else {
                        self.pc -= 1;
                        return op;
                    };
                    if !valid(dest) || self.code.get(dest) != Some(&opcodes::JUMPDEST) {
                        self.pc -= 1;
                        return op;
                    }
                    pay!(
                        gas_constants::MID + gas_constants::JUMPDEST,
                        JUMP_NATIVE_COST + STEP_NATIVE_COST + JUMPDEST_NATIVE_COST
                    );
                    self.stack.pop_and_ignore().unwrap();
                    self.pc = dest + 1;
                    *cycles += 1;
                }
                opcodes::ADD if depth >= 2 => {
                    pay!(gas_constants::VERYLOW, ADD_NATIVE_COST);
                    let (a, b) = self.stack.pop_1_and_peek_mut().unwrap();
                    *b += a;
                }
                opcodes::AND if depth >= 2 => {
                    pay!(gas_constants::VERYLOW, AND_NATIVE_COST);
                    let (a, b) = self.stack.pop_1_and_peek_mut().unwrap();
                    *b &= a;
                }
                opcodes::ISZERO if depth > 0 => {
                    pay!(gas_constants::VERYLOW, ISZERO_NATIVE_COST);
                    let top = self.stack.top_mut().unwrap();
                    *top = U256::from(u64::from(top.is_zero()));
                }
                _ => {
                    self.pc -= 1;
                    return op;
                }
            }
            *cycles += 1;
        }
    }

    #[inline(always)]
    fn try_pop_pair(&mut self, cycles: &mut i32) -> bool {
        use native_resource_constants::POP_NATIVE_COST;
        use zk_ee::system::evm::EvmStackInterface;
        if self.code.get(self.pc) != Some(&opcodes::POP)
            || self.stack.len() < 2
            || !try_charge_sequence(
                self.resources,
                2 * gas_constants::BASE,
                2 * STEP_NATIVE_COST + 2 * POP_NATIVE_COST,
            )
        {
            return false;
        }
        self.stack.pop_2().expect("two operands available");
        self.pc += 1;
        *cycles += 1;
        true
    }

    #[inline(always)]
    fn try_push_jump(&mut self, cycles: &mut i32, valid: impl FnOnce(usize) -> bool) -> bool {
        use native_resource_constants::*;
        use zk_ee::system::evm::EvmStackInterface;
        let start = self.pc;
        let Some((dest, conditional)) = push_jump(self.code, start) else {
            return false;
        };
        if self.stack.len() >= STACK_SIZE {
            return false;
        }
        let (taken, gas, native) = if conditional {
            let Ok(condition) = self.stack.peek_n(0) else {
                return false;
            };
            (!condition.is_zero(), gas_constants::HIGH, JUMPI_NATIVE_COST)
        } else {
            (true, gas_constants::MID, JUMP_NATIVE_COST)
        };
        // A false JUMPI never checks the destination. For a taken jump,
        // consume the landing only if both bitmap and byte agree.
        if taken && (!valid(dest) || self.code.get(dest) != Some(&opcodes::JUMPDEST)) {
            return false;
        }
        let gas = gas_constants::VERYLOW + gas + if taken { gas_constants::JUMPDEST } else { 0 };
        let native = STEP_NATIVE_COST
            + PUSH_NATIVE_COSTS[2]
            + STEP_NATIVE_COST
            + native
            + if taken {
                STEP_NATIVE_COST + JUMPDEST_NATIVE_COST
            } else {
                0
            };
        if !try_charge_sequence(self.resources, gas, native) {
            return false;
        }
        if conditional {
            self.stack.pop_and_ignore().expect("condition present");
        }
        self.pc = if taken { dest + 1 } else { start + 3 };
        *cycles += if taken { 2 } else { 1 };
        true
    }

    #[inline(always)]
    fn try_push_immediate(&mut self, cycles: &mut i32) -> bool {
        use native_resource_constants::*;
        use zk_ee::system::evm::EvmStackInterface;
        let Some(&[imm, op]) = self.code.get(self.pc..).and_then(|b| b.first_chunk::<2>()) else {
            return false;
        };
        let depth = self.stack.len();
        if depth == STACK_SIZE {
            return false;
        }
        let cost = match op {
            opcodes::ADD => ADD_NATIVE_COST,
            opcodes::SHL => SHL_NATIVE_COST,
            opcodes::SHR => SHR_NATIVE_COST,
            opcodes::DUP2..=opcodes::DUP16 if self.code.get(self.pc + 2) == Some(&opcodes::ADD) => {
                // The new immediate occupies DUP1. DUP2 reads the old top.
                let Ok(source) = self.stack.peek_n(usize::from(op - opcodes::DUP2)) else {
                    return false;
                };
                if depth > STACK_SIZE - 2
                    || !try_charge_sequence(
                        self.resources,
                        3 * gas_constants::VERYLOW,
                        PUSH_NATIVE_COSTS[1]
                            + DUP_NATIVE_COST
                            + ADD_NATIVE_COST
                            + 3 * STEP_NATIVE_COST,
                    )
                {
                    return false;
                }
                let mut value = source.clone();
                value += &U256::from(u64::from(imm));
                self.stack.push(&value).expect("two slots available");
                self.pc += 3;
                *cycles += 2;
                return true;
            }
            opcodes::PUSH1 => return self.try_push_mask(cycles),
            _ => return false,
        };
        if depth == 0
            || !try_charge_sequence(
                self.resources,
                2 * gas_constants::VERYLOW,
                PUSH_NATIVE_COSTS[1] + 2 * STEP_NATIVE_COST + cost,
            )
        {
            return false;
        }
        let top = self.stack.top_mut().expect("operand present");
        match op {
            opcodes::ADD => *top += &U256::from(u64::from(imm)),
            opcodes::SHL => *top <<= u32::from(imm),
            opcodes::SHR => *top >>= u32::from(imm),
            _ => unreachable!(),
        }
        self.pc += 2;
        *cycles += 1;
        true
    }

    #[inline(always)]
    fn try_push_mask(&mut self, cycles: &mut i32) -> bool {
        use native_resource_constants::{PUSH_NATIVE_COSTS, SHL_NATIVE_COST, SUB_NATIVE_COST};
        use zk_ee::system::evm::EvmStackInterface;
        const GAS: u64 = 5 * gas_constants::VERYLOW;
        // Reserve all three transient slots and both budgets
        // before skipping any intermediate state.
        const NATIVE: u64 =
            5 * STEP_NATIVE_COST + 3 * PUSH_NATIVE_COSTS[1] + SHL_NATIVE_COST + SUB_NATIVE_COST;
        let Some(width) = mask_width(self.code, self.pc) else {
            return false;
        };
        if self.stack.len() > STACK_SIZE - 3 || !try_charge_sequence(self.resources, GAS, NATIVE) {
            return false;
        }
        self.stack
            .push(&low_mask(width))
            .expect("three slots available");
        self.pc += 7;
        *cycles += 4;
        true
    }
}

#[inline(always)]
fn push_jump(code: &[u8], start: usize) -> Option<(usize, bool)> {
    let &[hi, lo, branch] = code.get(start..)?.first_chunk::<3>()?;
    let conditional = match branch {
        opcodes::JUMP => false,
        opcodes::JUMPI => true,
        _ => return None,
    };
    Some((usize::from(u16::from_be_bytes([hi, lo])), conditional))
}

#[inline(always)]
fn mask_width(code: &[u8], start: usize) -> Option<u8> {
    use opcodes::{PUSH1, SHL, SUB};
    if code.get(start) != Some(&1) {
        return None;
    }
    match code.get(start..)?.first_chunk::<7>()? {
        [1, PUSH1, 1, PUSH1, width, SHL, SUB] => Some(*width),
        _ => None,
    }
}

#[inline(always)]
fn low_mask(width: u8) -> U256 {
    let full = usize::from(width / 64);
    let partial = (1u64 << (width % 64)) - 1;
    U256::from_limbs(core::array::from_fn(|i| {
        if i < full {
            u64::MAX
        } else if i == full {
            partial
        } else {
            0
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use opcodes::{PUSH1, SHL, SUB};

    #[test]
    fn immediate_arithmetic_checks_transient_stack_and_resource_limits() {
        use native_resource_constants::*;
        use std::alloc::Global;
        use zk_ee::reference_implementations::{BaseResources, DecreasingNative};
        use zk_ee::system::{evm::EvmStackInterface, Computational, Resources};
        type R = BaseResources<DecreasingNative>;
        let fee = |gas, native| {
            R::from_ergs_and_native(
                Ergs(gas * ERGS_PER_GAS),
                DecreasingNative::from_computational(native),
            )
        };
        let value = U256::from_limbs([u64::MAX; 4]);
        for op in [
            opcodes::ADD,
            opcodes::SHL,
            opcodes::SHR,
            opcodes::DUP2,
            opcodes::DUP16,
        ] {
            let code = [1, op, opcodes::ADD];
            let dup = op >= opcodes::DUP2;
            let steps = if dup { 3u64 } else { 2u64 };
            let gas = steps * gas_constants::VERYLOW;
            let native = steps * STEP_NATIVE_COST
                + PUSH_NATIVE_COSTS[1]
                + match op {
                    opcodes::ADD => ADD_NATIVE_COST,
                    opcodes::SHL => SHL_NATIVE_COST,
                    opcodes::SHR => SHR_NATIVE_COST,
                    _ => DUP_NATIVE_COST + ADD_NATIVE_COST,
                };
            let need = if dup {
                usize::from(op - opcodes::DUP2) + 1
            } else {
                1
            };
            for (depth, g, n, success) in [
                (need - 1, gas, native, false),
                (STACK_SIZE - usize::from(dup), gas, native, false),
                (need, gas - 1, native, false),
                (need, gas, native - 1, false),
                (need, gas, native, true),
            ] {
                let mut stack = EvmStack::new_in(Global);
                for i in 0..depth {
                    if i == 0 {
                        stack.push(&value).unwrap();
                    } else {
                        stack.push_zero().unwrap();
                    }
                }
                let mut resources = fee(g, n);
                let mut seq = Sequence {
                    stack: &mut stack,
                    resources: &mut resources,
                    code: &code,
                    pc: 0,
                };
                let mut cycles = 0;
                assert_eq!(seq.try_push_immediate(&mut cycles), success);
                if success {
                    assert_eq!(*seq.resources, fee(0, 0));
                    assert_eq!(
                        (seq.pc, cycles, seq.stack.len()),
                        (steps as usize, steps as i32 - 1, depth + usize::from(dup))
                    );
                    let mut expected = value.clone();
                    match op {
                        opcodes::SHL => expected <<= 1u32,
                        opcodes::SHR => expected >>= 1u32,
                        _ => expected = U256::zero(),
                    }
                    assert_eq!(*seq.stack.peek_n(0).unwrap(), expected);
                } else {
                    assert_eq!(*seq.resources, fee(g, n));
                    assert_eq!((seq.pc, cycles, seq.stack.len()), (0, 0, depth));
                }
            }
        }
    }

    #[test]
    fn stack_loop_stops_before_a_failing_step_or_invalid_landing() {
        use native_resource_constants::*;
        use std::alloc::Global;
        use zk_ee::reference_implementations::{BaseResources, DecreasingNative};
        use zk_ee::system::{evm::EvmStackInterface, Computational, Resources};
        type R = BaseResources<DecreasingNative>;
        let code = [
            opcodes::DUP1,
            opcodes::JUMP,
            opcodes::JUMPDEST,
            opcodes::STOP,
        ];
        let gas = gas_constants::VERYLOW + gas_constants::MID + gas_constants::JUMPDEST;
        let native =
            3 * STEP_NATIVE_COST + DUP_NATIVE_COST + JUMP_NATIVE_COST + JUMPDEST_NATIVE_COST;
        for (valid, g, n, taken) in [
            (false, gas, native, false),
            (true, gas - 1, native, false),
            (true, gas, native - 1, false),
            (true, gas, native, true),
        ] {
            let mut resources = R::from_ergs_and_native(
                Ergs(g * ERGS_PER_GAS),
                DecreasingNative::from_computational(n),
            );
            let mut stack = EvmStack::new_in(Global);
            stack.push_u64(2).unwrap();
            let mut seq = Sequence {
                stack: &mut stack,
                resources: &mut resources,
                code: &code,
                pc: 0,
            };
            let mut cycles = 0;
            seq.run_stack(&mut cycles, |dest| valid && dest == 2);
            if taken {
                assert_eq!((seq.pc, cycles, seq.stack.len()), (3, 3, 1));
                assert_eq!(*seq.resources, R::empty());
            } else {
                assert_eq!((seq.pc, cycles, seq.stack.len()), (1, 1, 2));
                assert_eq!(
                    *seq.resources,
                    R::from_ergs_and_native(
                        Ergs((g - gas_constants::VERYLOW) * ERGS_PER_GAS),
                        DecreasingNative::from_computational(
                            n - STEP_NATIVE_COST - DUP_NATIVE_COST
                        )
                    )
                );
            }
        }
    }

    #[test]
    fn guarded_sequences_preserve_both_budgets_and_stack_on_fallback() {
        use native_resource_constants::*;
        use std::alloc::Global;
        use zk_ee::reference_implementations::{BaseResources, DecreasingNative};
        use zk_ee::system::{evm::EvmStackInterface, Computational, Resources};
        type R = BaseResources<DecreasingNative>;
        let fee = |gas, native| {
            R::from_ergs_and_native(
                Ergs(gas * ERGS_PER_GAS),
                DecreasingNative::from_computational(native),
            )
        };
        let mask = [1, PUSH1, 1, PUSH1, 160, SHL, SUB];
        let jump = [0, 3, opcodes::JUMPI, opcodes::JUMPDEST];
        let pop = [opcodes::POP];
        for (code, gas, native, depth) in [
            (
                &mask[..],
                15u64,
                3 * PUSH_NATIVE_COSTS[1] + 5 * STEP_NATIVE_COST + SHL_NATIVE_COST + SUB_NATIVE_COST,
                STACK_SIZE - 3,
            ),
            (
                &jump[..],
                14,
                PUSH_NATIVE_COSTS[2]
                    + 3 * STEP_NATIVE_COST
                    + JUMPI_NATIVE_COST
                    + JUMPDEST_NATIVE_COST,
                1,
            ),
            (&pop[..], 4, 2 * POP_NATIVE_COST + 2 * STEP_NATIVE_COST, 2),
        ] {
            let invalid_depth = match code.len() {
                1 => 1,
                4 => STACK_SIZE,
                _ => STACK_SIZE - 2,
            };
            for (g, n, depth, expected) in [
                (gas - 1, native, depth, false),
                (gas, native - 1, depth, false),
                (gas, native, invalid_depth, false),
                (gas, native, depth, true),
            ] {
                let mut stack = EvmStack::new_in(Global);
                for _ in 0..depth {
                    stack.push_one().unwrap();
                }
                let mut resources = fee(g, n);
                let mut seq = Sequence {
                    stack: &mut stack,
                    resources: &mut resources,
                    code,
                    pc: 0,
                };
                let mut cycles = 0;
                let success = match code.len() {
                    1 => seq.try_pop_pair(&mut cycles),
                    4 => seq.try_push_jump(&mut cycles, |dest| dest == 3),
                    _ => seq.try_push_mask(&mut cycles),
                };
                assert_eq!(success, expected);
                if success {
                    assert_eq!(*seq.resources, fee(0, 0));
                    assert_eq!(seq.pc, code.len());
                    let (count, remaining) = match code.len() {
                        1 => (1, 0),
                        4 => (2, 0),
                        _ => (4, STACK_SIZE - 2),
                    };
                    assert_eq!((cycles, seq.stack.len()), (count, remaining));
                } else {
                    assert_eq!(*seq.resources, fee(g, n));
                    assert_eq!((cycles, seq.pc, seq.stack.len()), (0, 0, depth));
                }
            }
        }
    }

    #[test]
    fn push_jump_matches_only_complete_immediates_and_jump_opcodes() {
        for branch in 0..=u8::MAX {
            let code = [opcodes::PUSH2, 0xab, 0xcd, branch];
            let expected = match branch {
                opcodes::JUMP => Some((0xabcd, false)),
                opcodes::JUMPI => Some((0xabcd, true)),
                _ => None,
            };
            assert_eq!(push_jump(&code, 1), expected);
            for end in 0..4 {
                assert_eq!(push_jump(&code[..end], 1), None);
            }
        }
    }

    #[test]
    fn push_mask_needs_the_entire_sequence_and_sets_the_low_bits() {
        for width in 0..=u8::MAX {
            let code = [1, PUSH1, 1, PUSH1, width, SHL, SUB];
            assert_eq!(mask_width(&code, 0), Some(width));
            for i in 0..7 {
                let mut changed = code;
                changed[i] ^= 1;
                if i != 4 {
                    assert_eq!(mask_width(&changed, 0), None);
                }
                assert_eq!(mask_width(&code[..i], 0), None);
            }
            for (i, limb) in low_mask(width).as_limbs().iter().enumerate() {
                for j in 0..64 {
                    assert_eq!((limb >> j) & 1 == 1, i * 64 + j < usize::from(width));
                }
            }
        }
    }
}
