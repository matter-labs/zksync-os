//! This module provides the core abstraction for accessing external state and data
//! during ZKsync OS execution. Oracles enable the system to query storage, preimages,
//! transaction data, and other non-deterministic information while maintaining
//! deterministic execution semantics required for zero-knowledge proofs.
//!
//! The oracle system is built around several key components:
//!
//! - **IOOracle trait**: Core interface for querying external data
//! - **Query system**: Type-safe query definitions with unique IDs (uniqueness is not enforced)
//! - **Serialization and deserialization**: `usize`-based data encoding/decoding
//! - **Query processors**: Server- or simulator-side handlers for specific query types
//!
//! # Security Model
//!
//! **Critical**: Oracle responses are treated as **untrusted input**. The oracle system does not validate data authenticity or correctness. All oracle
//! responses MUST be validated by the calling code before use.

pub mod basic_queries;
pub mod query_ids;
pub mod simple_oracle_query;
pub mod usize_serialization;
pub mod verified_code;

use crate::internal_error;
use crate::oracle::query_ids::NEXT_TX_SIZE_QUERY_ID;
use crate::oracle::usize_serialization::{UsizeDeserializable, UsizeSerializable};
use crate::system::errors::internal::InternalError;
use crate::utils::{Bytes32, UsizeAlignedByteBox};
use core::alloc::Allocator;
use core::mem::MaybeUninit;
use core::num::NonZeroU32;

/// Core trait for querying external, non-deterministic data during ZKsync OS execution. This is
/// an abstraction boundary on how ZKsync OS (system) gets IO information and eventually
/// updates state and/or sends messages to one more layer above.
///
/// This trait abstracts access to external state like storage, preimages, and transaction data.
/// Implementations provide the data without validating its correctness - validation occurs
/// at higher system layers. The interface is designed for zero-copy operation using exact-size
/// iterators over `usize` values.
///
/// # Design Notes
/// - All data exchange uses `usize` sequences for cross-architecture compatibility
/// - Query types are identified by `u32` IDs organized in namespaced ranges
///
/// # Security Implications
/// - Oracle responses are treated as untrusted input and MUST be validated
/// - Malformed responses can cause deserialization panics if not handled properly
/// - ZK proof verification (in combination with state and data commitments)
///   should ensure data correctness
pub trait IOOracle: 'static + Sized {
    fn verified_code(&mut self) -> Option<&mut verified_code::VerifiedCode> {
        None
    }

    /// Run ordinary native recovery while an RV64 advice recorder prepares its packet.
    #[cfg(all(not(target_arch = "riscv64"), target_pointer_width = "64"))]
    fn record_recovery<R>(
        &mut self,
        _request: [u64; 13],
        recover: impl FnOnce(&mut Self) -> R,
    ) -> R {
        recover(self)
    }

    /// Supply native blob advice while recording the corresponding guest frames.
    #[cfg(all(not(target_arch = "riscv64"), target_pointer_width = "64"))]
    fn record_blob(&mut self, _data: &[u8]) -> Option<([u8; 48], [u8; 48])> {
        None
    }

    /// Iterator type that oracle returns for raw usize values
    type RawIterator<'a>: ExactSizeIterator<Item = usize>;

    ///
    /// Main method to query oracle with typed input.
    /// Returns raw iterator over usize values that can be deserialized.
    ///
    fn raw_query<'a, I: UsizeSerializable + UsizeDeserializable>(
        &'a mut self,
        query_type: u32,
        input: &I,
    ) -> Result<Self::RawIterator<'a>, InternalError>;

    ///
    /// Main method to query oracle.
    /// Returns raw iterator.
    ///
    fn raw_query_with_empty_input<'a>(
        &'a mut self,
        query_type: u32,
    ) -> Result<Self::RawIterator<'a>, InternalError> {
        self.raw_query(query_type, &())
    }

    ///
    /// Convenience method to query oracle.
    /// Returns deserialized output.
    ///
    fn query_serializable<I: UsizeSerializable + UsizeDeserializable, O: UsizeDeserializable>(
        &mut self,
        query_type: u32,
        input: &I,
    ) -> Result<O, InternalError> {
        let mut it = self.raw_query(query_type, input)?;
        let result: O = UsizeDeserializable::from_iter(&mut it)?;

        // Validate that all data was consumed to detect malformed responses
        if it.next().is_some() {
            return Err(internal_error!("Oracle response contains excess data"));
        }

        Ok(result)
    }

    // Few wrappers that return output in convenient types

    ///
    /// Returns the requested type. Expects that such query type has trivial input parameters.
    ///
    fn query_with_empty_input<T: UsizeDeserializable>(
        &mut self,
        query_type: u32,
    ) -> Result<T, InternalError> {
        self.query_serializable::<_, T>(query_type, &())
    }

    ///
    /// Returns the byte length of the next transaction.
    ///
    /// If there are no more transactions returns `None`.
    /// Note: length can't be 0, as 0 interpreted as no more transactions.
    ///
    fn try_begin_next_tx(&mut self) -> Result<Option<NonZeroU32>, InternalError> {
        let size = self.query_with_empty_input::<u32>(NEXT_TX_SIZE_QUERY_ID)?;

        Ok(NonZeroU32::new(size))
    }

    ///
    /// Convenience to expose preimage into the preallocated buffer of bounded size.
    ///
    fn expose_preimage(
        &mut self,
        query_type: u32,
        hash: &Bytes32,
        destination: &mut [MaybeUninit<usize>],
    ) -> Result<usize, InternalError> {
        let mut it = self
            .raw_query(query_type, hash)
            .expect("must make an iterator for preimage");
        if it.len() > destination.len() {
            return Err(internal_error!(
                "preimage from oracle is longer than destination buffer"
            ));
        }
        let words_written = it.len();
        for word in destination.iter_mut().take(words_written) {
            unsafe {
                // Contract of ExactSizeIterator
                word.write(it.next().unwrap_unchecked());
            }
        }

        Ok(words_written)
    }

    ///
    /// Helper to perform a dynamic query, based on two queries
    /// (one for length and the next one for the actual data).
    ///
    fn get_bytes_from_query<A: Allocator, I: UsizeSerializable + UsizeDeserializable>(
        &mut self,
        length_query_id: u32, // must return number of bytes
        body_query_id: u32,   // must return
        input: &I,
        allocator: A,
    ) -> Result<Option<UsizeAlignedByteBox<A>>, InternalError> {
        use crate::internal_error;
        use crate::utils::USIZE_SIZE;

        let size = self.query_serializable::<I, u32>(length_query_id, input)?;
        if size == 0 {
            return Ok(None);
        }
        let num_bytes = size as usize;
        let num_words = num_bytes.div_ceil(USIZE_SIZE);
        // NOTE: we leave some slack for 64/32 bit arch mismatches
        let num_words = num_words.next_multiple_of(2);
        let body_query_it = self.raw_query(body_query_id, input)?;
        let body_it_len = body_query_it.len();
        if body_it_len > num_words {
            return Err(internal_error!("iterator len is inconsistent"));
        }
        // create buffer
        let mut buffer = UsizeAlignedByteBox::from_usize_iterator_in(body_query_it, allocator);
        buffer.truncated_to_byte_length(num_bytes);

        Ok(Some(buffer))
    }
}

/// Extended interface to allow to define supported query types. Only to be used on the other
/// end of the wire, but placed here for consistency
pub trait IOResponder {
    fn supports_query_id(&self, query_type: u32) -> bool;

    fn all_supported_query_ids<'a>(&'a self) -> impl ExactSizeIterator<Item = u32> + 'a;

    fn query_serializable_static<
        I: 'static + UsizeSerializable + UsizeDeserializable,
        O: 'static + UsizeDeserializable,
    >(
        &mut self,
        query_type: u32,
        input: &I,
    ) -> Result<O, InternalError>;
}
