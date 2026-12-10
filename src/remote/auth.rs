// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The link's cryptography: HMAC-SHA256 proofs, the session key, frame MACs,
//! and the hex/nonce helpers around them.
//!
//! The pairing handshake establishes a 32-byte per-node token. Everything
//! after it is derived from that one secret:
//!
//! - node proof = `HMAC(token, "mnemo-node/v1/node-proof" || nN || nH)`
//! - hub proof  = `HMAC(token, "mnemo-node/v1/hub-proof"  || nN || nH)`
//! - session key = `HMAC(token, "mnemo-node/v1/session-key" || nN || nH)`
//! - frame MAC  = `HMAC(session_key, dir || seq_be8 || json)`, `dir` being
//!   `b'N'` node→hub and `b'H'` hub→node, `seq_be8` the sequence number as 8
//!   big-endian bytes
//!
//! where `nN`/`nH` are the node's and the hub's 32-byte nonces. The role
//! label differs between the two proofs, so a captured proof can never be
//! reflected back as the other side's proof, and the direction byte keeps a
//! frame from being replayed the other way. All comparisons are constant
//! time (the fold pattern of `mcp_server::token_matches`, copied rather than
//! shared — the app crate owns that one).

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use std::mem::MaybeUninit;

/// The frame-MAC direction byte of a node→hub frame.
pub const DIR_NODE_TO_HUB: u8 = b'N';
/// The frame-MAC direction byte of a hub→node frame.
pub const DIR_HUB_TO_NODE: u8 = b'H';

/// HMAC label of the node's token proof.
pub const NODE_PROOF_LABEL: &[u8] = b"mnemo-node/v1/node-proof";
/// HMAC label of the hub's token proof.
pub const HUB_PROOF_LABEL: &[u8] = b"mnemo-node/v1/hub-proof";
/// HMAC label of the per-link session key.
pub const SESSION_KEY_LABEL: &[u8] = b"mnemo-node/v1/session-key";

/// A 32-byte secret or nonce.
pub type Bytes32 = [u8; 32];

/// A 32-byte per-node token (established at pairing, stored hex).
pub type Token = Bytes32;

/// A 32-byte handshake nonce.
pub type Nonce = Bytes32;

type HmacSha256 = Hmac<Sha256>;

/// HMAC-SHA256 over the concatenation of `parts`. The key may have any
/// length; HMAC hashes a long key before use.
pub fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> Bytes32 {
    let mut mac = <HmacSha256 as KeyInit>::new_from_slice(key)
        .expect("HMAC accepts a key of any length");
    for part in parts {
        mac.update(part);
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&mac.finalize().into_bytes());
    out
}

/// Compare two byte strings in constant time (length leaks, content does not).
/// The fold is the one `src-tauri/src/mnemo2/mcp_server.rs` uses for bearer
/// tokens; it is copied here because the library may not depend on the app
/// crate.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .fold(0u8, |diff, (x, y)| diff | (x ^ y))
            == 0
}

/// Lowercase hex encoding.
pub fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Decode lowercase or uppercase hex. Odd lengths and non-hex characters are
/// rejected.
pub fn hex_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let (pairs, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

/// Parse a 64-hex string into its 32 bytes.
pub fn parse_32_hex(text: &str) -> Option<Bytes32> {
    let bytes = hex_decode(text)?;
    <[u8; 32]>::try_from(bytes.as_slice()).ok()
}

/// 32 random bytes for a token or nonce, drawn straight from the OS CSPRNG.
///
/// All 256 bits are random. The buffer is filled uninitialized, so no constant
/// array literal ever flows into a key; a failing OS random source is fatal,
/// as it is for `Uuid::new_v4`.
pub fn random_32() -> Bytes32 {
    let mut slots = [MaybeUninit::<u8>::uninit(); 32];
    let filled: &[u8] = getrandom::fill_uninit(&mut slots).expect("the OS random source failed");
    <[u8; 32]>::try_from(filled).expect("fill_uninit fills the whole buffer")
}

/// A fresh 32-byte handshake nonce.
pub fn random_nonce() -> Nonce {
    random_32()
}

/// A fresh 32-byte node token.
pub fn random_token() -> Token {
    random_32()
}

/// The node's token proof, hex encoded.
pub fn node_proof(token: &Token, node_nonce: &Nonce, hub_nonce: &Nonce) -> String {
    hex_encode(&proof(token, NODE_PROOF_LABEL, node_nonce, hub_nonce))
}

/// The hub's token proof, hex encoded.
pub fn hub_proof(token: &Token, node_nonce: &Nonce, hub_nonce: &Nonce) -> String {
    hex_encode(&proof(token, HUB_PROOF_LABEL, node_nonce, hub_nonce))
}

/// Verify a proof string against the expected one, in constant time.
pub fn verify_proof(given: &str, expected: &str) -> bool {
    match (hex_decode(given), hex_decode(expected)) {
        (Some(given), Some(expected)) => constant_time_eq(&given, &expected),
        _ => false,
    }
}

fn proof(token: &Token, label: &[u8], node_nonce: &Nonce, hub_nonce: &Nonce) -> Bytes32 {
    hmac_sha256(token, &[label, node_nonce, hub_nonce])
}

/// The per-link session key both ends derive after a successful handshake.
pub fn session_key(token: &Token, node_nonce: &Nonce, hub_nonce: &Nonce) -> Bytes32 {
    hmac_sha256(token, &[SESSION_KEY_LABEL, node_nonce, hub_nonce])
}

/// The MAC of one frame, hex encoded: `HMAC(session_key, dir || seq_be8 ||
/// json)`.
pub fn frame_mac(session_key: &[u8], dir: u8, seq: u64, json: &[u8]) -> String {
    hex_encode(&frame_mac_bytes(session_key, dir, seq, json))
}

/// Verify a frame MAC string in constant time.
pub fn verify_frame_mac(session_key: &[u8], dir: u8, seq: u64, json: &[u8], mac_hex: &str) -> bool {
    let Some(given) = hex_decode(mac_hex) else {
        return false;
    };
    constant_time_eq(&given, &frame_mac_bytes(session_key, dir, seq, json))
}

fn frame_mac_bytes(session_key: &[u8], dir: u8, seq: u64, json: &[u8]) -> Bytes32 {
    hmac_sha256(
        session_key,
        &[&[dir][..], &seq.to_be_bytes(), json],
    )
}

#[cfg(test)]
#[path = "auth_tests.rs"]
mod tests;
