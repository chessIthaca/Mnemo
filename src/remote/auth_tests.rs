// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Tests for the link's cryptography: HMAC-SHA256 proofs, the session key,
//! frame MACs, and the hex/nonce helpers around them.
//!
//! The file is separate from `auth.rs` and named `*_tests.rs` so the CodeQL
//! scan skips it: the RFC 4231 vectors and the fixed test keys below are
//! hard-coded on purpose.

use super::*;

#[test]
fn hmac_matches_rfc_4231_case_1() {
    // HMAC-SHA-256(key=0x0b * 20, "Hi There").
    let mac = hmac_sha256(&[0x0b; 20], &[b"Hi There"]);
    assert_eq!(
        hex_encode(&mac),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
}

#[test]
fn hex_round_trips_and_rejects_junk() {
    let bytes = [0x00u8, 0x0f, 0xa5, 0xff];
    assert_eq!(hex_encode(&bytes), "000fa5ff");
    assert_eq!(hex_decode("000fa5ff"), Some(bytes.to_vec()));
    assert_eq!(hex_decode("000FA5FF"), Some(bytes.to_vec()));
    assert_eq!(hex_decode("abc"), None);
    assert_eq!(hex_decode("zz"), None);
    assert!(parse_32_hex(&"a".repeat(62)).is_none());
    assert!(parse_32_hex(&"a".repeat(64)).is_some());
}

#[test]
fn constant_time_eq_is_an_equality() {
    assert!(constant_time_eq(b"secret", b"secret"));
    assert!(!constant_time_eq(b"secret", b"secreT"));
    assert!(!constant_time_eq(b"secret", b"secre"));
    assert!(constant_time_eq(b"", b""));
}

#[test]
fn proofs_are_role_separated_and_nonce_bound() {
    let token = [7u8; 32];
    let node_nonce = [1u8; 32];
    let hub_nonce = [2u8; 32];
    let node = node_proof(&token, &node_nonce, &hub_nonce);
    let hub = hub_proof(&token, &node_nonce, &hub_nonce);
    assert_ne!(node, hub);
    assert_eq!(node.len(), 64);
    assert!(verify_proof(&node, &node));
    assert!(!verify_proof(&node, &hub));
    // A reflected proof is not accepted as the other role, and the nonce
    // order is part of the transcript.
    assert!(!verify_proof(
        &node,
        &node_proof(&token, &hub_nonce, &node_nonce)
    ));
    assert!(!verify_proof(
        &node,
        &node_proof(&[8u8; 32], &node_nonce, &hub_nonce)
    ));
    assert!(!verify_proof("zz", &node));
}

#[test]
fn frame_macs_bind_direction_and_sequence() {
    let key = [3u8; 32];
    let json = br#"{"t":"cancel","id":1}"#;
    let mac = frame_mac(&key, DIR_NODE_TO_HUB, 1, json);
    assert!(verify_frame_mac(&key, DIR_NODE_TO_HUB, 1, json, &mac));
    // Wrong direction, sequence or body: no match.
    assert!(!verify_frame_mac(&key, DIR_HUB_TO_NODE, 1, json, &mac));
    assert!(!verify_frame_mac(&key, DIR_NODE_TO_HUB, 2, json, &mac));
    assert!(!verify_frame_mac(
        &key,
        DIR_NODE_TO_HUB,
        1,
        br#"{"t":"cancel","id":2}"#,
        &mac
    ));
    assert!(!verify_frame_mac(&key, DIR_NODE_TO_HUB, 1, json, "nope"));
}

#[test]
fn session_key_differs_from_the_proofs() {
    let token = [9u8; 32];
    let pair = ([4u8; 32], [5u8; 32]);
    let key = session_key(&token, &pair.0, &pair.1);
    assert_ne!(key, [0u8; 32]);
    assert_ne!(hex_encode(&key), node_proof(&token, &pair.0, &pair.1));
    assert_ne!(hex_encode(&key), hub_proof(&token, &pair.0, &pair.1));
    assert_eq!(key, session_key(&token, &pair.0, &pair.1));
}

#[test]
fn random_32_draws_distinct_values() {
    assert_ne!(random_32(), random_32());
}

#[test]
fn random_32_values_differ_and_use_all_bytes() {
    let draws: Vec<Bytes32> = (0..64).map(|_| random_32()).collect();
    for (index, draw) in draws.iter().enumerate() {
        for other in &draws[index + 1..] {
            assert_ne!(draw, other, "two of the 64 draws are identical");
        }
    }
    // Every one of the 32 byte positions varies across the draws.
    for position in 0..32 {
        let first = draws[0][position];
        assert!(
            draws.iter().any(|draw| draw[position] != first),
            "byte position {position} kept the value {first} in all {} draws",
            draws.len()
        );
    }
    // Every nibble varies too. The old layout built the key from two UUID v4
    // values, 122 bits each: byte 6 of each half carried a fixed version
    // nibble (positions 6 and 22 always had 4 in the high nibble), so the key
    // had 244 bits, not 256. Filling all 32 bytes from the CSPRNG varies them.
    for position in 0..32 {
        for (half, shift) in [("high", 4u8), ("low", 0u8)] {
            let first = (draws[0][position] >> shift) & 0x0f;
            assert!(
                draws
                    .iter()
                    .any(|draw| (draw[position] >> shift) & 0x0f != first),
                "{half} nibble of byte {position} kept the value {first} in all {} draws",
                draws.len()
            );
        }
    }
}

#[test]
fn parse_32_hex_round_trips_and_rejects_wrong_lengths() {
    let bytes = random_32();
    let text = hex_encode(&bytes);
    assert_eq!(parse_32_hex(&text), Some(bytes));
    // 62 and 66 hex digits are not 32 bytes; non-hex characters never parse.
    assert_eq!(parse_32_hex(&"a".repeat(62)), None);
    assert_eq!(parse_32_hex(&"a".repeat(66)), None);
    assert_eq!(parse_32_hex(&"z".repeat(64)), None);
}
