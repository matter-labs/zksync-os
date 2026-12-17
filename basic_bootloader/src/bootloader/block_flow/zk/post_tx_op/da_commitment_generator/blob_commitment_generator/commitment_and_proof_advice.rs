use zk_ee::internal_error;
use zk_ee::oracle::usize_serialization::{UsizeDeserializable, UsizeSerializable};
use zk_ee::system::errors::internal::InternalError;
use zk_ee::utils::exact_size_chain::ExactSizeChain;

pub const BLOB_COMMITMENT_AND_PROOF_QUERY_ID: u32 =
    zk_ee::oracle::query_ids::ADVICE_SUBSPACE_MASK | 0x20;
pub const BLOB_RESIDUE_QUERY_ID: u32 = zk_ee::oracle::query_ids::ADVICE_SUBSPACE_MASK | 0x21;

#[repr(C, align(8))]
pub struct KZGCommitmentAndProof {
    pub commitment: [u8; 48],
    pub proof: [u8; 48],
}

impl UsizeSerializable for KZGCommitmentAndProof {
    const USIZE_LEN: usize = 96 / size_of::<usize>();

    fn iter(&self) -> impl ExactSizeIterator<Item = usize> {
        cfg_if::cfg_if!(
            if #[cfg(target_endian = "big")] {
                compile_error!("unsupported architecture: big endian arch is not supported")
            } else {
                #[allow(clippy::needless_return)]
                return ExactSizeChain::new(
                    self.commitment.as_chunks::<{ core::mem::size_of::<usize>() }>().0.iter().map(|chunk| usize::from_le_bytes(*chunk)),
                    self.proof.as_chunks::<{ core::mem::size_of::<usize>() }>().0.iter().map(|chunk| usize::from_le_bytes(*chunk)),
                );
            }
        );
    }
}

impl UsizeDeserializable for KZGCommitmentAndProof {
    const USIZE_LEN: usize = <Self as UsizeSerializable>::USIZE_LEN;

    fn from_iter(src: &mut impl ExactSizeIterator<Item = usize>) -> Result<Self, InternalError> {
        const FIELD_USIZE_LEN: usize = 48 / core::mem::size_of::<usize>();
        let mut out = Self {
            commitment: [0u8; 48],
            proof: [0u8; 48],
        };
        unsafe {
            let commitment_usize_ptr = out.commitment.as_mut_ptr().cast::<usize>();
            for i in 0..FIELD_USIZE_LEN {
                commitment_usize_ptr
                    .add(i)
                    .write(src.next().ok_or(internal_error!(
                        "KZGCommitmentAndProof deserialization failed"
                    ))?);
            }
            let proof_usize_ptr = out.proof.as_mut_ptr().cast::<usize>();
            for i in 0..FIELD_USIZE_LEN {
                proof_usize_ptr
                    .add(i)
                    .write(src.next().ok_or(internal_error!(
                        "KZGCommitmentAndProof deserialization failed"
                    ))?);
            }
        }

        Ok(out)
    }
}

pub trait BlobCommitmentAndProofAdvisor {
    #[cfg(target_arch = "riscv64")]
    fn read_residue(&mut self) -> crypto::bls12_381::Fq12;
    fn get_blob_commitment_and_proof_advice(&mut self, data: &[u8]) -> KZGCommitmentAndProof;
}

pub struct OracleBasedBlobCommitmentAndProofAdvisor<'a, O: zk_ee::oracle::IOOracle> {
    pub oracle: &'a mut O,
}

impl<'a, O: zk_ee::oracle::IOOracle> BlobCommitmentAndProofAdvisor
    for OracleBasedBlobCommitmentAndProofAdvisor<'a, O>
{
    #[cfg(target_arch = "riscv64")]
    fn read_residue(&mut self) -> crypto::bls12_381::Fq12 {
        use crypto::ark_ff::PrimeField;
        use crypto::bls12_381::{Fq, Fq12, Fq2, Fq6};
        let mut words = self
            .oracle
            .raw_query_with_empty_input(BLOB_RESIDUE_QUERY_ID)
            .unwrap();
        assert_eq!(words.len(), 72, "invalid residue length");
        let mut fq = || {
            let mut n = [0u64; 6];
            for v in &mut n {
                *v = words.next().unwrap() as u64;
            }
            Fq::from_bigint(crypto::BigInt(n)).expect("noncanonical residue")
        };
        let mut fq2 = || Fq2::new(fq(), fq());
        let mut fq6 = || Fq6::new(fq2(), fq2(), fq2());
        Fq12::new(fq6(), fq6())
    }

    fn get_blob_commitment_and_proof_advice(&mut self, data: &[u8]) -> KZGCommitmentAndProof {
        #[cfg(all(not(target_arch = "riscv64"), target_pointer_width = "64"))]
        if let Some((commitment, proof)) = self.oracle.record_blob(data) {
            return KZGCommitmentAndProof { commitment, proof };
        }

        self.oracle
            .query_serializable(
                BLOB_COMMITMENT_AND_PROOF_QUERY_ID,
                &(data.as_ptr() as usize as u64, data.len() as u64),
            )
            .expect("must deserialize commitment and proof")
    }
}
