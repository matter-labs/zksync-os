//! This module defines query IDs used to identify different types of oracle requests within
//! the ZKsync OS execution environment.
//!
//! Query IDs are organized using a hierarchical bitmask system for namespace isolation:
//! - Top-level masks define major categories (reserved, basic functionality)
//! - Second-level masks define subcategories within each major category
//! - Individual query IDs are assigned within each subcategory
//!
//! **NOTE**: This list is not exhaustive. Additional implementation-specific query IDs can be
//! defined in the corresponding system components (e.g. `modexp` queries)
//! as needed. The bitmask structure provides namespace isolation to prevent conflicts between
//! different subsystems.
//!
//! **IMPORTANT**: Query ID uniqueness is not enforced on the caller side. Oracle responses
//! are non-deterministic by nature and MUST be treated as untrusted input. All oracle
//! responses should either be:
//! - Treated as opaque byte arrays, or
//! - Validated against additional constraints during deserialization or subsequent usage

// # Query ID Bitmask Structure

/// Top bit (0x80_00_00_00) reserved
pub const RESERVED_SUBSPACE_MASK: u32 = 0x80_00_00_00;
/// Second bit (0x40_00_00_00) for basic oracle functionality
pub const BASIC_SUBSPACE_MASK: u32 = 0x40_00_00_00;

// - Second byte organizes different query subcategories

/// System-level queries (e.g. disconnect oracle)
#[allow(clippy::identity_op)]
pub const SYSTEM_SUBSPACE_MASK: u32 = BASIC_SUBSPACE_MASK | 0x00_00_00_00; // 0x40000000
/// Generic queries
pub const GENERIC_SUBSPACE_MASK: u32 = BASIC_SUBSPACE_MASK | 0x00_01_00_00; // 0x40010000
/// Preimage and hash-related queries
pub const PREIMAGE_SUBSPACE_MASK: u32 = BASIC_SUBSPACE_MASK | 0x00_02_00_00; // 0x40020000
/// Account state and storage queries
pub const ACCOUNT_AND_STORAGE_SUBSPACE_MASK: u32 = BASIC_SUBSPACE_MASK | 0x00_03_00_00; // 0x40030000
/// State root and Merkle path queries
pub const STATE_AND_MERKLE_PATHS_SUBSPACE_MASK: u32 = BASIC_SUBSPACE_MASK | 0x00_04_00_00; // 0x40040000
/// Computational advice queries (e.g. division/modexp advice)
pub const ADVICE_SUBSPACE_MASK: u32 = BASIC_SUBSPACE_MASK | 0x00_05_00_00; // 0x40050000

// ========== Advice Subspace Queries ==========

/// Query to get division hint (quotient, remainder) for U256 values.
/// Guest sends pointers to dividend and divisor; host returns q and r.
/// Guest verifies q * d + r == n and r < d using delegated arithmetic.
pub const U256_DIV_REM_ADVICE_QUERY_ID: u32 = ADVICE_SUBSPACE_MASK | 0x30; // 0x40050030

/// Query to get wide div_rem hint (quotient) for a 512-bit dividend and 256-bit divisor.
/// Guest sends pointers to dividend_lo, dividend_hi, and divisor; host returns q_lo and q_hi.
/// Guest derives remainder r = dividend - q*divisor and verifies 0 <= r < divisor.
pub const U256_WIDE_DIV_REM_ADVICE_QUERY_ID: u32 = ADVICE_SUBSPACE_MASK | 0x31; // 0x40050031

/// Query to get the quotient of a 512-bit dividend by a 256-bit divisor in as many 256-bit words
/// as it has, for a querier that holds the operands in one block (a product formed over its two
/// factors, next to the modulus, is one).
/// Guest sends one pointer to the block `[divisor, dividend_lo, dividend_hi]`. Host returns one
/// word that says how long the quotient is, then the quotient: after a zero word its low 256 bits,
/// which are all of it; after any other word its low and its high 256 bits.
/// Guest derives r = dividend - q*divisor and verifies 0 <= r < divisor, with one 512-bit product
/// for a quotient of one word and with two otherwise. The check of the claimed length must hold:
/// there is no second query.
pub const U256_WIDE_DIV_REM_SIZED_ADVICE_QUERY_ID: u32 = ADVICE_SUBSPACE_MASK | 0x32; // 0x40050032

/// Transaction-related queries
pub const TRANSACTION_SUBSPACE_MASK: u32 = BASIC_SUBSPACE_MASK | 0x00_06_00_00; // 0x40060000
/// Block- (and batch-) related queries
pub const BLOCK_SUBSPACE_MASK: u32 = BASIC_SUBSPACE_MASK | 0x00_07_00_00; // 0x40070000

/// Special case: UART output query ID (for debugging purposes)
pub const UART_QUERY_ID: u32 = 0xff_ff_ff_ff;

// ========== System Subspace Queries ==========

/// Signal to disconnect from external oracle and switch to autonomous execution mode
#[allow(clippy::identity_op)]
pub const DISCONNECT_ORACLE_QUERY_ID: u32 = SYSTEM_SUBSPACE_MASK | 0; // 0x40000000

// ========== Preimage Subspace Queries ==========

/// Query to retrieve preimage data for a given hash
#[allow(clippy::identity_op)]
pub const GENERIC_PREIMAGE_QUERY_ID: u32 = PREIMAGE_SUBSPACE_MASK | 0; // 0x40020000

/// Query to retrieve FRI proof bytes (sidecar) for a given
/// `statement_versioned_hash`.
pub const FRI_PROOF_QUERY_ID: u32 = PREIMAGE_SUBSPACE_MASK | 1; // 0x40020001

// ========== Account and Storage Subspace Queries ==========

/// Query to get the initial value of a storage slot before any modifications in the current block/batch
#[allow(clippy::identity_op)]
pub const INITIAL_STORAGE_SLOT_VALUE_QUERY_ID: u32 = ACCOUNT_AND_STORAGE_SUBSPACE_MASK | 0; // 0x40030000

// ========== State and Merkle Paths Subspace Queries ==========

/// Query to get the initial state commitment (root hash) before block execution
#[allow(clippy::identity_op)]
pub const INITIAL_STATE_COMMITMENT_QUERY_ID: u32 = STATE_AND_MERKLE_PATHS_SUBSPACE_MASK | 0; // 0x40040000

// ========== Transaction Subspace Queries ==========

/// Query to get the size (in bytes) of the next transaction to be processed
#[allow(clippy::identity_op)]
pub const NEXT_TX_SIZE_QUERY_ID: u32 = TRANSACTION_SUBSPACE_MASK | 0; // 0x40060000

/// Query to get transaction data words for the current transaction being processed
pub const TX_DATA_WORDS_QUERY_ID: u32 = TRANSACTION_SUBSPACE_MASK | 1; // 0x40060001

/// Query to get transaction encoding format.
pub const TX_ENCODING_FORMAT_QUERY_ID: u32 = TRANSACTION_SUBSPACE_MASK | 2; // 0x40060002

/// Query to get sender address of the transaction.
pub const TX_FROM_QUERY_ID: u32 = TRANSACTION_SUBSPACE_MASK | 3; // 0x40060003

// ========== Block or batch Subspace Queries ==========

/// Query to retrieve block metadata (timestamp, number, etc.) from the oracle
#[allow(clippy::identity_op)]
pub const BLOCK_METADATA_QUERY_ID: u32 = BLOCK_SUBSPACE_MASK | 0; // 0x40070000

/// Query to get the data required for state correctness proving (e.g. previous state commitment)
pub const ZK_PROOF_DATA_INIT_QUERY_ID: u32 = BLOCK_SUBSPACE_MASK | 1; // 0x40070001
/// Query to get needed DA commitment scheme.
pub const DA_COMMITMENT_SCHEME_QUERY_ID: u32 = BLOCK_SUBSPACE_MASK | 2; // 0x40070002
/// Query to get historical block hashes.
pub const HISTORICAL_BLOCK_HASH_QUERY_ID: u32 = BLOCK_SUBSPACE_MASK | 3; // 0x40070003
/// Query to retrieve static chain-level execution configuration.
pub const CHAIN_CONFIG_QUERY_ID: u32 = BLOCK_SUBSPACE_MASK | 4; // 0x40070004
