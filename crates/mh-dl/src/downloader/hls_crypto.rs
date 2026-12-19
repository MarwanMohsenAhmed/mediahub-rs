//! AES-128-CBC decryption for HLS `#EXT-X-KEY:METHOD=AES-128` media segments.
//!
//! Uses the `aes` block cipher directly (manual CBC chaining + PKCS#7 unpadding) so no
//! extra cipher-mode crate is required and the implementation works fully offline.

use aes::cipher::{Array, BlockCipherDecrypt, KeyInit};
use aes::Aes128;

/// Per-fragment decryption material (resolved key bytes + IV).
#[derive(Debug, Clone, Copy)]
pub(crate) struct FragmentCrypto {
    pub(crate) key: [u8; 16],
    pub(crate) iv: [u8; 16],
}

/// Computes the RFC 8216 default IV for a segment with the given media sequence number
/// (128-bit big-endian integer).
pub(crate) fn media_sequence_iv(sequence: u64) -> [u8; 16] {
    let mut iv = [0u8; 16];
    iv[8..].copy_from_slice(&sequence.to_be_bytes());
    iv
}

/// Decrypts `data` with AES-128-CBC (PKCS#7 padding) using `key` and `iv`.
pub(crate) fn decrypt_aes128_cbc(
    data: &[u8],
    key: &[u8; 16],
    iv: &[u8; 16],
) -> Result<Vec<u8>, String> {
    if data.is_empty() || data.len() % 16 != 0 {
        return Err(format!(
            "ciphertext length {} is not a positive multiple of 16",
            data.len()
        ));
    }
    let cipher = Aes128::new(&Array::from(*key));
    let mut out = Vec::with_capacity(data.len());
    let mut prev = *iv;
    for chunk in data.chunks_exact(16) {
        let mut block_bytes = [0u8; 16];
        block_bytes.copy_from_slice(chunk);
        let mut block = Array::from(block_bytes);
        cipher.decrypt_block(&mut block);
        let mut plain = [0u8; 16];
        for (i, slot) in plain.iter_mut().enumerate() {
            *slot = block[i] ^ prev[i];
        }
        out.extend_from_slice(&plain);
        prev.copy_from_slice(chunk);
    }
    let pad = *out
        .last()
        .ok_or_else(|| "decrypted output is empty".to_string())? as usize;
    if pad == 0 || pad > 16 || pad > out.len() {
        return Err(format!("invalid PKCS#7 padding length {pad}"));
    }
    let pad_byte = pad as u8;
    if out[out.len() - pad..].iter().any(|&b| b != pad_byte) {
        return Err("invalid PKCS#7 padding bytes".to_string());
    }
    out.truncate(out.len() - pad);
    Ok(out)
}

/// Test helper: encrypts `plaintext` with AES-128-CBC + PKCS#7 padding.
#[cfg(test)]
pub(crate) fn encrypt_aes128_cbc(plaintext: &[u8], key: &[u8; 16], iv: &[u8; 16]) -> Vec<u8> {
    use aes::cipher::BlockCipherEncrypt;

    let pad_len = 16 - (plaintext.len() % 16);
    let mut padded = plaintext.to_vec();
    padded.extend(std::iter::repeat_n(pad_len as u8, pad_len));
    let cipher = Aes128::new(&Array::from(*key));
    let mut out = Vec::with_capacity(padded.len());
    let mut prev = *iv;
    for chunk in padded.chunks_exact(16) {
        let mut xored = [0u8; 16];
        for (i, slot) in xored.iter_mut().enumerate() {
            *slot = chunk[i] ^ prev[i];
        }
        let mut block = Array::from(xored);
        cipher.encrypt_block(&mut block);
        let mut ciphertext_block = [0u8; 16];
        ciphertext_block.copy_from_slice(&block);
        out.extend_from_slice(&ciphertext_block);
        prev = ciphertext_block;
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_various_lengths_and_multi_block_payloads() {
        let key = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];
        let iv = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f,
        ];
        for len in [0usize, 1, 15, 16, 17, 31, 32, 100, 4096] {
            let plaintext: Vec<u8> = (0..len).map(|i| (i * 7 + 3) as u8).collect();
            let ciphertext = encrypt_aes128_cbc(&plaintext, &key, &iv);
            assert_eq!(ciphertext.len() % 16, 0);
            let decrypted = decrypt_aes128_cbc(&ciphertext, &key, &iv).expect("decrypt");
            assert_eq!(decrypted, plaintext, "roundtrip failed for len {len}");
        }
    }

    #[test]
    fn known_nist_first_block_cbc_decrypts() {
        // NIST SP 800-38A F.2.1 CBC-AES128 first block: plaintext 6bc1bee2... encrypted
        // with key 2b7e1516... and IV 000102...0f yields 7649abac8119b246cee98e9b12e9197d.
        // Decrypt raw block by appending a valid PKCS#7 final block encrypted with our
        // helper and asserting the first 16 bytes match the known plaintext.
        let key = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];
        let iv = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f,
        ];
        let expected_first = [
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93,
            0x17, 0x2a,
        ];
        let known_ciphertext_block = [
            0x76, 0x49, 0xab, 0xac, 0x81, 0x19, 0xb2, 0x46, 0xce, 0xe9, 0x8e, 0x9b, 0x12, 0xe9,
            0x19, 0x7d,
        ];
        // Build full plaintext: known block + "tail" (4 bytes) padded via encrypt helper;
        // splice the known ciphertext block as the first CBC block so decrypt must chain
        // the CBC XOR using it as the next block's previous-ciphertext input.
        let tail = b"TAIL";
        let full_plain = [expected_first.as_slice(), tail.as_slice()].concat();
        let mut ciphertext = known_ciphertext_block.to_vec();
        // Encrypt second block manually: C2 = E(P2_padded ^ C1).
        let pad_len = 16 - (tail.len() % 16);
        let mut tail_padded = tail.to_vec();
        tail_padded.extend(std::iter::repeat_n(pad_len as u8, pad_len));
        let cipher = Aes128::new(&Array::from(key));
        let mut xored = [0u8; 16];
        for (i, slot) in xored.iter_mut().enumerate() {
            *slot = tail_padded[i] ^ known_ciphertext_block[i];
        }
        let mut block = Array::from(xored);
        use aes::cipher::BlockCipherEncrypt;
        cipher.encrypt_block(&mut block);
        let mut c2 = [0u8; 16];
        c2.copy_from_slice(&block);
        ciphertext.extend_from_slice(&c2);
        let decrypted = decrypt_aes128_cbc(&ciphertext, &key, &iv).expect("decrypt");
        assert_eq!(decrypted, full_plain);
    }

    #[test]
    fn rejects_bad_length_and_bad_padding() {
        let key = [0u8; 16];
        let iv = [0u8; 16];
        assert!(decrypt_aes128_cbc(&[0u8; 15], &key, &iv).is_err());
        assert!(decrypt_aes128_cbc(&[], &key, &iv).is_err());
        // A zero block decrypts to garbage with almost certainly invalid padding.
        let garbage = [0xAAu8; 16];
        assert!(decrypt_aes128_cbc(&garbage, &key, &iv).is_err());
    }

    #[test]
    fn media_sequence_iv_is_big_endian_128_bit() {
        assert_eq!(
            media_sequence_iv(7),
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7]
        );
        assert_eq!(
            media_sequence_iv(0x0102_0304_0506_0708),
            [0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]
        );
    }
}
