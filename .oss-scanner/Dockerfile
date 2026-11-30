# Build for Anthropic's OSS Scanner (https://github.com/anthropics/oss-scanner, projects/zksync-os), which clones the
# public matter-labs/zksync-os anonymously and builds main with this file. In the private repository the git dependencies
# need a token, so this build works only on the public tree. Mirrors the `tests` job of .github/workflows/ci.yml: the
# nightly toolchain from
# rust-toolchain.toml (and zksync_os/rust-toolchain.toml, which the guest build uses), cargo-binutils, and
# cargo-airbender. All pins are read at build time, so a bump needs no edit here.
FROM debian:bookworm
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl git build-essential pkg-config libssl-dev clang cmake python3 \
    && rm -rf /var/lib/apt/lists/*

# CARGO_PROFILE_RELEASE_DEBUG and ZKSYNC_USE_CUDA_STUBS are set as in CI. The scan inherits these variables, so its
# `cargo test --release` reuses the build below instead of starting over.
ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH \
    CARGO_INCREMENTAL=0 \
    CARGO_PROFILE_RELEASE_DEBUG=false \
    ZKSYNC_USE_CUDA_STUBS=true

COPY . /src
WORKDIR /src

# Both toolchain files, with the components the root one lists (rust-src, llvm-tools-preview) plus rustfmt for
# patches. rustup does not install a missing toolchain on its own once the network is gone.
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none \
    && for file in rust-toolchain.toml zksync_os/rust-toolchain.toml; do \
         channel="$(sed -n 's/^channel = "\(.*\)"/\1/p' "$file")"; \
         rustup toolchain install "$channel" --profile minimal -c rust-src -c llvm-tools-preview -c rustfmt || exit 1; \
       done \
    && rustup default "$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)" \
    && rustc --version

# cargo-airbender builds the RISC-V guest. It is installed from the airbender-platform revision that the guest itself
# is built against (zksync_os/Cargo.lock), because the scanner clones anonymously: the revision CI pins in
# .github/actions/setup-toolchain can depend on private repositories, which CI reads with a token.
RUN rev="$(sed -n 's|^source = "git+https://github.com/matter-labs/airbender-platform?rev=\([0-9a-f]*\)#.*|\1|p' \
             zksync_os/Cargo.lock | sort -u)" \
    && test "$(printf '%s\n' "$rev" | wc -l)" -eq 1 && test -n "$rev" \
    && cargo install cargo-binutils --locked \
    && cargo install cargo-airbender --git https://github.com/matter-labs/airbender-platform --rev "$rev" --locked \
    && rm -rf "$CARGO_HOME/registry/src" "$CARGO_HOME/git/checkouts"

# The guest binaries, as CI builds them (zksync_os/dist/<app>/app.bin). The test rig runs for_tests through the
# RISC-V transpiler when ZKSYNC_RISC_V_RUN=true; tests/instances/multiblock_batch and tests/binary_checker read the
# production ones.
RUN cd zksync_os \
    && ./dump_bin.sh --type for-tests \
    && ./dump_bin.sh --type singleblock-batch \
    && ./dump_bin.sh --type multiblock-batch

# Every default-member test binary, in the release profile CI uses (the rig is too slow in debug). That profile links
# each test binary with fat LTO, which takes several GB, so the jobs are bounded by memory (one per 6 GB).
RUN jobs="$(awk '/^MemTotal:/ { print int($2 / 6291456) }' /proc/meminfo)" \
    && cargo test --release --no-run -j "$(( jobs > 0 ? jobs : 1 ))"

# Nothing below this line, or in the scan, may download a crate.
ENV CARGO_NET_OFFLINE=true

# Offline from here, and this must succeed: the test set is fully built and fetches nothing.
RUN cargo test --release --no-run --offline > /tmp/offline.log 2>&1 || { tail -n 50 /tmp/offline.log; exit 1; }; \
    rm -f /tmp/offline.log

# Smoke-test the suite as CI runs it, proving run included. Test failures do not fail the build. Only the summaries
# are printed, because the full output exceeds the build log's limit.
RUN ZKSYNC_RISC_V_RUN=true timeout 1800 cargo test --release --no-fail-fast > /tmp/tests.log 2>&1; \
    status=$?; \
    grep -E '^test result:|^test .* FAILED$|^error: ' /tmp/tests.log; \
    if [ "$status" -ne 0 ]; then echo "WARNING: cargo test --release exited with $status (failures or timeout)"; fi; \
    rm -f /tmp/tests.log

# Start the scan from a tree identical to HEAD, so a patch carries only its own changes.
RUN git checkout -- . && git status --short
