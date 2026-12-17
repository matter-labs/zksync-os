//! Native producer for the framed full-block advice pipe.
//!
//! `BP_RECOVERY_CPUS` accepts a comma-separated list of advice worker CPUs. The BN254
//! worker takes the last CPU and signature recovery uses the others, or both share the
//! only CPU in a one-element list. Without the list, the BN254 worker inherits affinity.
#![feature(allocator_api)]
#![cfg_attr(target_arch = "x86_64", feature(portable_simd))]

mod native_advice;
mod oracle;
mod preimages;

use std::{
    cell::RefCell,
    env,
    io::{self, BufWriter, Read, Write},
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};

struct Output {
    pipe: BufWriter<io::Stdout>,
    hash: Sha256,
    bytes: Vec<u8>,
    send_wall: Duration,
}

impl Output {
    fn publish(&mut self, words: &[u64]) -> io::Result<()> {
        assert!((1..=1024).contains(&words.len()));
        self.bytes.clear();
        self.bytes.extend((words.len() as u32).to_le_bytes());
        for word in words {
            self.bytes.extend(word.to_le_bytes());
        }
        self.hash.update(&self.bytes[4..]);
        let write = Instant::now();
        self.pipe.write_all(&self.bytes)?;
        self.pipe.flush()?;
        self.send_wall += write.elapsed();
        Ok(())
    }
}

fn monotonic_ns() -> anyhow::Result<u64> {
    let mut time = std::mem::MaybeUninit::uninit();
    // SAFETY: Linux initializes the timespec on a successful clock_gettime.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, time.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: The successful call above initialized both fields.
    let time = unsafe { time.assume_init() };
    Ok(u64::try_from(time.tv_sec)? * 1_000_000_000 + u64::try_from(time.tv_nsec)?)
}

fn run(path: &Path, block: u64, transactions: usize) -> anyhow::Result<()> {
    let timed = env::var_os("BP_ADVICE_CLOCK").is_some();
    let input = native_advice::stage(path, block, transactions)?;
    let mut pipe = BufWriter::with_capacity(4 + 8 * 1024, io::stdout());
    pipe.write_all(if timed { b"BPADV002" } else { b"BPADV001" })?;
    pipe.write_all(&block.to_le_bytes())?;
    pipe.flush()?;
    let mut start = [0];
    io::stdin().read_exact(&mut start)?;
    anyhow::ensure!(start == [1], "expected constructor start byte");

    let output = Rc::new(RefCell::new(Output {
        pipe,
        hash: Sha256::new(),
        bytes: Vec::with_capacity(4 + 8 * 1024),
        send_wall: Duration::ZERO,
    }));
    let writer = Rc::clone(&output);
    let native_entry_ns = if timed { Some(monotonic_ns()?) } else { None };
    let started = Instant::now();
    let (outputs, count) = native_advice::construct(
        input,
        Box::new(move |words| {
            writer
                .borrow_mut()
                .publish(words)
                .expect("write advice frame");
        }),
    )?;
    let native_ns = u64::try_from(started.elapsed().as_nanos())?;
    let Output {
        mut pipe,
        hash,
        send_wall,
        ..
    } = Rc::into_inner(output)
        .expect("native recorder retained the publisher")
        .into_inner();
    pipe.write_all(&0u32.to_le_bytes())?;
    pipe.write_all(&(count as u64).to_le_bytes())?;
    pipe.write_all(&(outputs.len() as u32).to_le_bytes())?;
    for value in outputs {
        pipe.write_all(&value.to_le_bytes())?;
    }
    pipe.write_all(&hash.finalize())?;
    pipe.write_all(&native_ns.to_le_bytes())?;
    pipe.write_all(&u64::try_from(send_wall.as_nanos())?.to_le_bytes())?;
    if let Some(native_entry_ns) = native_entry_ns {
        pipe.write_all(&native_entry_ns.to_le_bytes())?;
    }
    pipe.flush()?;
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [path, block, transactions, parent] = args.as_slice() else {
        anyhow::bail!("expected input directory, block number, transaction count, and parent PID");
    };
    let parent: libc::pid_t = parent.parse()?;
    // SAFETY: this changes only the calling process's parent-death signal.
    let armed = unsafe {
        libc::prctl(
            libc::PR_SET_PDEATHSIG,
            libc::SIGKILL as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
        )
    };
    if armed != 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: getppid has no pointer or caller preconditions. Checking after
    // arming also rejects the case where the original parent already exited.
    anyhow::ensure!(
        unsafe { libc::getppid() } == parent,
        "advice constructor parent exited before startup"
    );
    let path = Path::new(path).to_owned();
    let block = block.parse()?;
    let transactions = transactions.parse()?;
    std::thread::Builder::new()
        .name("bp-advgen".into())
        .stack_size(64 << 20)
        .spawn(move || run(&path, block, transactions))?
        .join()
        .expect("native constructor panicked")
}
