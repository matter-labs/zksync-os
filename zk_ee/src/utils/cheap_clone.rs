/// Using this trait allows using Copy instead of Clone on RISCV target. It is
/// useful for types like errors which contain less fields when compiled for
/// RISCV
pub trait CheapCloneRiscV {
    /// Clone for standard target, Copy if on RISC-V.
    /// Used for performance on small types
    fn clone_or_copy(&self) -> Self;
}

#[cfg(proving_target)]
impl<T> CheapCloneRiscV for T
where
    T: Copy,
{
    #[inline]
    fn clone_or_copy(&self) -> Self {
        *self
    }
}

#[cfg(not(proving_target))]
impl<T> CheapCloneRiscV for T
where
    T: Clone,
{
    #[inline]
    fn clone_or_copy(&self) -> Self {
        self.clone()
    }
}
