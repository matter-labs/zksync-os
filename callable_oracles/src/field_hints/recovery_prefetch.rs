use crypto::hints::{FieldHintOp, RecoveryRequest};
use crypto::secp256k1::{
    field::FieldElement, hooks::DefaultSecp256k1Hooks,
    oracle_implementations::witness::recovery_witness, scalars::Scalar, Affine, RecoveryWitness,
};
use std::{collections::HashMap, sync::mpsc::Receiver};

use super::*;

type Key = [[u8; 32]; 5];

pub struct PreparedRecovery(Key, Option<RecoveryWitness>);

fn key(request: RecoveryRequest) -> Key {
    let mut x = [0; 32];
    let mut y = [0; 32];
    request.point().write_coordinates(&mut x, &mut y);
    [
        request.r.to_be_bytes(),
        request.s.to_be_bytes(),
        request.message.to_be_bytes(),
        x,
        y,
    ]
}

impl PreparedRecovery {
    pub fn compute(digest: [u8; 32], r: [u8; 32], s: [u8; 32], odd: bool) -> Option<Self> {
        let x = FieldElement::from_bytes(&r)?;
        let r = Scalar::from_be_bytes_checked(&r)?;
        let s = Scalar::from_be_bytes_checked(&s)?;
        if r.is_zero() || s.is_zero() {
            return None;
        }
        let message = Scalar::from_be_bytes_reduced(&digest);
        let point = Affine::lift_x_with_hooks(&x, odd, &mut DefaultSecp256k1Hooks)?;
        let request = RecoveryRequest::new(&point, &r, &s, &message);
        Some(Self(
            key(request),
            recovery_witness(&point, &r, &s, &message),
        ))
    }
}

pub struct NativeFieldOpsWithRecovery {
    inbox: Receiver<PreparedRecovery>,
    pending: HashMap<Key, Option<RecoveryWitness>>,
    hits: usize,
    misses: usize,
}

impl NativeFieldOpsWithRecovery {
    pub fn new(inbox: Receiver<PreparedRecovery>) -> Self {
        Self {
            inbox,
            pending: HashMap::new(),
            hits: 0,
            misses: 0,
        }
    }
}

impl Drop for NativeFieldOpsWithRecovery {
    fn drop(&mut self) {
        if oracle_provider::query_timing::enabled() {
            eprintln!(
                "early recovery cache: {} hits, {} misses",
                self.hits, self.misses
            );
        }
    }
}

impl OracleQueryProcessor for NativeFieldOpsWithRecovery {
    fn supported_memory_query_ids(&self) -> Vec<u32> {
        NativeFieldOpsQuery.supported_memory_query_ids()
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
        let (op, address, size) =
            read_field_hint_request(memory, input_word).expect("native field hint request");
        if op == FieldHintOp::Secp256k1RecoveryWitness as u32 {
            self.pending.extend(
                self.inbox
                    .try_iter()
                    .map(|PreparedRecovery(key, response)| (key, response)),
            );
            let operand = Operand::new(memory, HintTarget::Native, address, size);
            let request = operand.native_value::<RecoveryRequest>();
            if let Some(witness) = self.pending.get(&key(request)) {
                let started = oracle_provider::query_timing::start();
                use crypto::hints::{HintAnswer as CryptoAnswer, HintTarget as CryptoTarget};
                let encode = |target, output: &mut Vec<u32>| match witness {
                    Some(witness) => CryptoAnswer::write(&(true, witness.clone()), target, output),
                    None => CryptoAnswer::write(&false, target, output),
                };
                if mode.produces_native_run_responses() {
                    encode(CryptoTarget::Native, native_run_responses);
                }
                if mode.produces_guest_run_responses() {
                    encode(CryptoTarget::Guest, guest_run_responses);
                }
                self.hits += 1;
                oracle_provider::query_timing::record(query_id, Some(op), started);
                return;
            }
            self.misses += 1;
        }
        NativeFieldOpsQuery.process_memory_query(
            query_id,
            input_word,
            memory,
            mode,
            native_run_responses,
            guest_run_responses,
        );
    }
}
