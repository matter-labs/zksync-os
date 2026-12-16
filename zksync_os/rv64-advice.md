# Build and replay the v0.5.6 guest on RV64

The RV64 guest reads one little-endian u64 per advice instruction. In the
default format, each original u32 occupies one u64 and is zero-extended.
The `rv64-packed-advice` feature packs each pair of u32 payload words into one
u64, with the first word in the low half. Select the same format in the tape
producer and guest build.

Both formats use the original u32 response length and request encoding. The batch count is a
standalone u32. The chain-config response follows it, and the final
disconnect is an empty response. The RV64 blob guest reads a
commitment/proof response followed by a BLS12-381 residue response for each
blob. On the host, `callable_oracles::blob_kzg_commitment::blob_kzg_rv64_advice`
constructs these two responses from the blob's encoded data in either format.

To transcode a tape from a successful unpacked replay:

```sh
python3 zksync_os/pack_rv64_advice.py input.bin replay.json output.bin
```

Record `reads` (the total number of u64 reads), `writes` (all CSR writes in
order), and `frames` (one `[read_offset, request_end]` pair at the first read
after each request). The offsets count advice reads and writes independently,
starting at zero, and `request_end` is exclusive. This identifies count and
disconnect frames by their query IDs. Use `--unpack` and the same record to
reverse the conversion.

## Build the guest

Use the repository's pinned nightly and its `rust-src` component. The
lockfile selects the Airbender Platform RV64 companion revision. If it is
available only in a local clone, point Git at that clone for the locked
platform URL. Run from the workspace root:

```sh
RUSTFLAGS="-C link-arg=-T$PWD/zksync_os/bp-linker.ld -C link-arg=--no-relax -C passes=lower-atomic --remap-path-prefix=$PWD=/src/zksync-os" \
  cargo build -Zjson-target-spec --locked --release --manifest-path zksync_os/Cargo.toml \
  --bin rv64 --target zksync_os/rv64i-zmmul-bp.json \
  -Zbuild-std=core,alloc,compiler_builtins \
  -Zbuild-std-features=compiler-builtins-mem --features rv64-guest,proving,production
```

Add `multiblock-batch` for batches. Add `rv64-blake2s` for the BLAKE2s Full and
Node calls, which require a Base profile admitting the BLAKE2s table. Keccak
uses software in every build.
