use zk_ee::{
    oracle::usize_serialization::{UsizeDeserializable, UsizeSerializable},
    oracle::IOOracle,
    system::errors::internal::InternalError,
};

pub trait NonDeterminismCSRSourceImplementation: 'static + Clone + Copy + core::fmt::Debug {
    /// Each payload read returns both u32 halves of a response word.
    /// The length prefix still counts u32s.
    const PACKED_RESPONSES: bool = false;

    fn csr_read_impl() -> usize;
    fn csr_write_impl(value: usize);
}

#[cfg_attr(
    not(all(target_arch = "riscv64", feature = "multiblock-batch")),
    derive(Clone, Copy, Debug)
)]
pub struct CsrBasedIOOracle<I: NonDeterminismCSRSourceImplementation> {
    #[cfg(all(target_arch = "riscv64", feature = "multiblock-batch"))]
    verified: Option<&'static mut zk_ee::oracle::verified_code::VerifiedCode>,
    _marker: core::marker::PhantomData<I>,
}

pub struct CsrBasedIOOracleIterator<I: NonDeterminismCSRSourceImplementation> {
    remaining: usize,
    _marker: core::marker::PhantomData<I>,
}

impl<I: NonDeterminismCSRSourceImplementation> Iterator for CsrBasedIOOracleIterator<I> {
    type Item = usize;
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            None
        } else {
            self.remaining -= 1;
            let low = I::csr_read_impl();
            #[cfg(target_pointer_width = "64")]
            let low = if I::PACKED_RESPONSES {
                low
            } else {
                low | (I::csr_read_impl() << 32)
            };
            Some(low)
        }
    }
}

impl<I: NonDeterminismCSRSourceImplementation> ExactSizeIterator for CsrBasedIOOracleIterator<I> {
    fn len(&self) -> usize {
        self.remaining
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DummyCSRImpl;

impl NonDeterminismCSRSourceImplementation for DummyCSRImpl {
    fn csr_read_impl() -> usize {
        0
    }
    fn csr_write_impl(_value: usize) {}
}
impl<I: NonDeterminismCSRSourceImplementation> CsrBasedIOOracle<I> {
    pub fn init() -> Self {
        Self {
            #[cfg(all(target_arch = "riscv64", feature = "multiblock-batch"))]
            verified: None,
            _marker: core::marker::PhantomData,
        }
    }
    #[cfg(all(target_arch = "riscv64", feature = "multiblock-batch"))]
    pub fn with_verified_code(
        mut self,
        cache: &'static mut zk_ee::oracle::verified_code::VerifiedCode,
    ) -> Self {
        self.verified = Some(cache);
        self
    }
}

impl<NDS: NonDeterminismCSRSourceImplementation> IOOracle for CsrBasedIOOracle<NDS> {
    #[cfg(all(target_arch = "riscv64", feature = "multiblock-batch"))]
    fn verified_code(&mut self) -> Option<&mut zk_ee::oracle::verified_code::VerifiedCode> {
        self.verified.as_deref_mut()
    }

    type RawIterator<'a> = CsrBasedIOOracleIterator<NDS>;

    fn raw_query<'a, I: UsizeSerializable + UsizeDeserializable>(
        &'a mut self,
        query_type: u32,
        input: &I,
    ) -> Result<Self::RawIterator<'a>, InternalError> {
        const WORDS_PER_USIZE: usize = size_of::<usize>() / size_of::<u32>();
        NDS::csr_write_impl(query_type as usize);
        let iter_to_write = UsizeSerializable::iter(input);
        // write length
        let iterator_len = iter_to_write.len();
        assert!(iterator_len == <I as UsizeSerializable>::USIZE_LEN);
        NDS::csr_write_impl(iterator_len * WORDS_PER_USIZE);
        // write content
        let mut remaining_len = iterator_len;
        for value in iter_to_write {
            assert!(remaining_len != 0);
            NDS::csr_write_impl(value & u32::MAX as usize);
            #[cfg(target_pointer_width = "64")]
            NDS::csr_write_impl(value >> 32);
            remaining_len -= 1;
        }
        assert!(remaining_len == 0);
        // We can expect that length of the result is returned via read.
        let response_words = NDS::csr_read_impl();
        let response_words = if NDS::PACKED_RESPONSES {
            u32::try_from(response_words)
                .map_err(|_| zk_ee::internal_error!("oracle response length exceeds u32"))?
                as usize
        } else {
            response_words
        };
        if response_words % WORDS_PER_USIZE != 0 {
            return Err(zk_ee::internal_error!("odd RV64 oracle response length"));
        }
        let remaining_len = response_words / WORDS_PER_USIZE;
        let it = CsrBasedIOOracleIterator::<NDS> {
            remaining: remaining_len,
            _marker: core::marker::PhantomData,
        };

        Ok(it)
    }
}
