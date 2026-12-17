use std::{
    cell::{Cell, RefCell},
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    num::NonZeroUsize,
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

use forward_system::run::rv64_advice::{run_packed_batch, RecoveryConfig};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use zk_ee::{
    oracle::{
        query_ids::{U256_DIV_REM_ADVICE_QUERY_ID, U256_WIDE_DIV_REM_ADVICE_QUERY_ID},
        usize_serialization::{UsizeDeserializable, UsizeSerializable},
        IOOracle,
    },
    system::errors::internal::InternalError,
};

const FIELD: u32 = basic_system::system_functions::field_ops::FIELD_OPS_ADVISE_QUERY_ID;
const BLOB: u32 = basic_bootloader::bootloader::block_flow::zk::da_commitment_generator::BLOB_COMMITMENT_AND_PROOF_QUERY_ID;

#[derive(Deserialize)]
struct Query {
    id: String,
    input: Vec<u32>,
    offset_words: usize,
    response_words: usize,
}

#[derive(Deserialize)]
struct Block {
    transactions: Vec<String>,
}

struct Captured {
    queries: std::vec::IntoIter<Query>,
    words: Vec<u8>,
    remaining: Rc<Cell<usize>>,
    end: usize,
}

impl Captured {
    fn open(path: &Path) -> anyhow::Result<(Self, NonZeroUsize)> {
        let queries = BufReader::new(File::open(path.join("oracle-queries.jsonl"))?)
            .lines()
            .map(|line| Ok(serde_json::from_str::<Query>(&line?)?))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let words = fs::read(path.join("oracle.le"))?;
        let mut queries = queries.into_iter();
        let first = queries
            .next()
            .ok_or_else(|| anyhow::anyhow!("missing block count"))?;
        anyhow::ensure!(
            first.id == "deadbeef"
                && first.input.is_empty()
                && first.offset_words == 0
                && first.response_words == 1
        );
        let count = u32::from_le_bytes(
            words
                .first_chunk()
                .ok_or_else(|| anyhow::anyhow!("missing block count"))?
                .to_owned(),
        );
        let remaining = Rc::new(Cell::new(queries.len()));
        Ok((
            Self {
                queries,
                words,
                remaining,
                end: 1,
            },
            NonZeroUsize::try_from(count as usize)?,
        ))
    }

    fn response(&mut self, id: u32, inputs: impl IntoIterator<Item = usize>) -> Vec<usize> {
        let query = self
            .queries
            .next()
            .unwrap_or_else(|| panic!("extra native query {id:08x}"));
        self.remaining.set(self.queries.len());
        assert_eq!(
            u32::from_str_radix(&query.id, 16).unwrap(),
            id,
            "query at word {}",
            query.offset_words
        );
        let inputs = inputs.into_iter().collect::<Vec<_>>();
        let mut expected = query
            .input
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[low, high]| *low as usize | (*high as usize) << 32)
            .collect::<Vec<_>>();
        assert_eq!(query.input.len(), 2 * inputs.len());
        if matches!(
            id,
            FIELD | U256_DIV_REM_ADVICE_QUERY_ID | U256_WIDE_DIV_REM_ADVICE_QUERY_ID | BLOB
        ) {
            // These queries include a process-local address in the first word.
            expected[0] = inputs[0];
        }
        assert_eq!(
            inputs, expected,
            "inputs for {id:08x} at word {}",
            query.offset_words
        );
        assert_eq!(query.offset_words, self.end + 1);
        assert_eq!(
            u32::from_le_bytes(self.words[self.end * 4..][..4].try_into().unwrap()) as usize,
            query.response_words
        );
        self.end = query.offset_words + query.response_words;
        if self.queries.len() == 0 {
            assert_eq!(4 * self.end, self.words.len());
        }
        let bytes = &self.words[4 * query.offset_words..4 * self.end];
        let (words, tail) = bytes.as_chunks::<8>();
        assert!(tail.is_empty());
        words.iter().copied().map(usize::from_le_bytes).collect()
    }
}

impl IOOracle for Captured {
    type RawIterator<'a> = std::vec::IntoIter<usize>;

    fn raw_query<'a, I: UsizeSerializable + UsizeDeserializable>(
        &'a mut self,
        id: u32,
        input: &I,
    ) -> Result<Self::RawIterator<'a>, InternalError> {
        Ok(self
            .response(id, UsizeSerializable::iter(input))
            .into_iter())
    }

    fn record_blob(&mut self, data: &[u8]) -> Option<([u8; 48], [u8; 48])> {
        let response = self.response(BLOB, [0, data.len()]);
        assert_eq!(response.len(), 12);
        let bytes: Vec<_> = response.into_iter().flat_map(usize::to_le_bytes).collect();
        Some((
            bytes[..48].try_into().unwrap(),
            bytes[48..].try_into().unwrap(),
        ))
    }
}

const FRAME_WORDS: usize = 1024;

struct TapeOutput {
    out: io::StdoutLock<'static>,
    framed: bool,
    buffer: [u8; FRAME_WORDS * 8 + 4],
    words: usize,
    hash: Sha256,
    pipe_wall: Duration,
}

impl TapeOutput {
    fn append(&mut self, words: &[u64]) -> io::Result<()> {
        for &word in words {
            let at = 4 + 8 * self.words;
            self.buffer[at..at + 8].copy_from_slice(&word.to_le_bytes());
            self.words += 1;
            if self.words == FRAME_WORDS {
                self.flush_frame()?;
            }
        }
        Ok(())
    }

    fn flush_frame(&mut self) -> io::Result<()> {
        if self.words == 0 {
            return Ok(());
        }
        self.buffer[..4].copy_from_slice(&(self.words as u32).to_le_bytes());
        let end = 4 + 8 * self.words;
        let start = if self.framed {
            self.hash.update(&self.buffer[4..end]);
            0
        } else {
            4
        };
        let writing = Instant::now();
        self.out.write_all(&self.buffer[start..end])?;
        self.out.flush()?;
        self.pipe_wall += writing.elapsed();
        self.words = 0;
        Ok(())
    }
}

fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (directory, workers, protocol) = match args.as_slice() {
        [directory, workers] => (directory, workers, None),
        [flag, workers, directory, block, transactions, _parent] if flag == "--protocol" => {
            (directory, workers, Some((block, transactions)))
        }
        _ => anyhow::bail!("usage: packed_capture CAPTURE_DIR WORKERS or --protocol WORKERS CAPTURE_DIR ID TXS PARENT"),
    };
    let directory = Path::new(directory);
    let workers = workers
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("invalid worker count"))?
        .parse()?;
    let (source, blocks) = Captured::open(directory)?;
    let remaining = source.remaining.clone();
    let mut transactions = Vec::new();
    let mut block_files = fs::read_dir(directory.join("blocks"))?
        .map(|entry| Ok(entry?.path()))
        .collect::<io::Result<Vec<_>>>()?;
    block_files.retain(|path| {
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with(".replay.json")
    });
    block_files.sort_by_key(|path| {
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .split('.')
            .next()
            .unwrap()
            .parse::<u64>()
            .unwrap()
    });
    anyhow::ensure!(
        block_files.len() == blocks.get(),
        "unexpected number of block replay files"
    );
    for path in block_files {
        let block: Block = serde_json::from_reader(BufReader::new(File::open(path)?))?;
        for raw in block.transactions {
            transactions.push(hex::decode(raw.strip_prefix("0x").unwrap_or(&raw))?);
        }
    }

    let mut out = io::stdout().lock();
    if let Some((id, txs)) = protocol {
        let id: u64 = id
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("invalid batch ID"))?
            .parse()?;
        let txs: usize = txs
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("invalid transaction count"))?
            .parse()?;
        anyhow::ensure!(transactions.len() == txs, "unexpected transaction count");
        let blob_id = format!("{BLOB:08x}");
        if source
            .queries
            .as_slice()
            .iter()
            .any(|query| query.id == blob_id)
        {
            // Load c-kzg's per-process settings before announcing READY.
            callable_oracles::blob_kzg_commitment::blob_kzg_commitment_and_proof(&[]);
        }
        out.write_all(b"BPADV001")?;
        out.write_all(&id.to_le_bytes())?;
        out.flush()?;
        let mut start = [0];
        io::stdin().read_exact(&mut start)?;
        anyhow::ensure!(start == [1], "invalid constructor START byte");
    }
    let started = Instant::now();
    let output = Rc::new(RefCell::new(TapeOutput {
        out,
        framed: protocol.is_some(),
        buffer: [0; FRAME_WORDS * 8 + 4],
        words: 0,
        hash: Sha256::new(),
        pipe_wall: Duration::ZERO,
    }));
    let publish = output.clone();
    let result = run_packed_batch(
        source,
        blocks,
        RecoveryConfig {
            signed_transactions: transactions,
            workers,
        },
        move |words| {
            publish
                .borrow_mut()
                .append(words)
                .expect("write RV64 advice")
        },
        |_, _, _| {},
    )
    .map_err(|error| anyhow::anyhow!("{error:?}"))?;
    anyhow::ensure!(remaining.get() == 0, "unused source responses");
    let mut output = output.borrow_mut();
    output.flush_frame()?;
    if protocol.is_some() {
        let wall = started.elapsed();
        let digest = output.hash.clone().finalize();
        let pipe = output.pipe_wall;
        output.out.write_all(&0u32.to_le_bytes())?;
        output.out.write_all(&(result.words as u64).to_le_bytes())?;
        output
            .out
            .write_all(&(result.output.len() as u32).to_le_bytes())?;
        for word in result.output {
            output.out.write_all(&u64::from(word).to_le_bytes())?;
        }
        output.out.write_all(&digest)?;
        output
            .out
            .write_all(&(wall.as_nanos() as u64).to_le_bytes())?;
        output
            .out
            .write_all(&(pipe.as_nanos() as u64).to_le_bytes())?;
        output.out.flush()?;
    }
    eprintln!(
        "native_ms={:.6} native_sink_ms={:.6} words={} recoveries={} prewarmed={} fallbacks={} output={:?}",
        result.native_wall.as_secs_f64() * 1e3,
        result.native_sink_wall.as_secs_f64() * 1e3,
        result.words,
        result.recoveries,
        result.prewarmed,
        result.fallbacks,
        result.output,
    );
    Ok(())
}
