//! AES-128 in CBC mode with PKCS#7 padding: what Chromium-family browsers encrypt their
//! cookie values with (`v10`/`v11`, IV of 16 spaces). Written out here, like the SHA-256 in
//! `hash.rs`, so the engine stays free of a crypto dependency for one 16-byte-key job.
//! Checked against the FIPS-197 vector and OpenSSL's output in the tests.
//!
//! This is not constant-time and is only meant for data that is already on the user's disk.

use std::sync::OnceLock;

struct Tables {
    sbox: [u8; 256],
    inv_sbox: [u8; 256],
}

/// GF(2^8) product with the AES polynomial.
fn gmul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0;
    while b != 0 {
        if b & 1 != 0 {
            p ^= a;
        }
        let high = a & 0x80;
        a <<= 1;
        if high != 0 {
            a ^= 0x1b;
        }
        b >>= 1;
    }
    p
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        // The S-box from its definition: the multiplicative inverse, then the affine map.
        let mut sbox = [0u8; 256];
        let (mut p, mut q) = (1u8, 1u8);
        loop {
            p = p ^ (p << 1) ^ if p & 0x80 != 0 { 0x1b } else { 0 };
            q ^= q << 1;
            q ^= q << 2;
            q ^= q << 4;
            if q & 0x80 != 0 {
                q ^= 0x09;
            }
            sbox[p as usize] = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4) ^ 0x63;
            if p == 1 {
                break;
            }
        }
        sbox[0] = 0x63;
        let mut inv_sbox = [0u8; 256];
        for (i, &s) in sbox.iter().enumerate() {
            inv_sbox[s as usize] = i as u8;
        }
        Tables { sbox, inv_sbox }
    })
}

type Block = [u8; 16];

/// The 11 round keys of an AES-128 key.
fn expand(key: &[u8; 16]) -> [Block; 11] {
    let t = tables();
    let mut w = [[0u8; 4]; 44];
    for (i, word) in w.iter_mut().enumerate().take(4) {
        word.copy_from_slice(&key[4 * i..4 * i + 4]);
    }
    let mut rcon = 1u8;
    for i in 4..44 {
        let mut temp = w[i - 1];
        if i % 4 == 0 {
            temp = [
                t.sbox[temp[1] as usize] ^ rcon,
                t.sbox[temp[2] as usize],
                t.sbox[temp[3] as usize],
                t.sbox[temp[0] as usize],
            ];
            rcon = gmul(rcon, 2);
        }
        for j in 0..4 {
            w[i][j] = w[i - 4][j] ^ temp[j];
        }
    }
    let mut keys = [[0u8; 16]; 11];
    for (r, k) in keys.iter_mut().enumerate() {
        for c in 0..4 {
            k[4 * c..4 * c + 4].copy_from_slice(&w[4 * r + c]);
        }
    }
    keys
}

fn add_round_key(s: &mut Block, k: &Block) {
    for (a, b) in s.iter_mut().zip(k) {
        *a ^= b;
    }
}

fn sub_bytes(s: &mut Block, table: &[u8; 256]) {
    for b in s.iter_mut() {
        *b = table[*b as usize];
    }
}

/// Row `r` of the column-major state moves left by `r` (`inverse`: right).
fn shift_rows(s: &mut Block, inverse: bool) {
    let old = *s;
    for r in 0..4 {
        for c in 0..4 {
            let from = (c + r) % 4;
            if inverse {
                s[r + 4 * from] = old[r + 4 * c];
            } else {
                s[r + 4 * c] = old[r + 4 * from];
            }
        }
    }
}

fn mix_columns(s: &mut Block, m: [u8; 4]) {
    for c in 0..4 {
        let a = [s[4 * c], s[4 * c + 1], s[4 * c + 2], s[4 * c + 3]];
        for r in 0..4 {
            s[4 * c + r] = gmul(a[0], m[(4 - r) % 4])
                ^ gmul(a[1], m[(5 - r) % 4])
                ^ gmul(a[2], m[(6 - r) % 4])
                ^ gmul(a[3], m[(7 - r) % 4]);
        }
    }
}

fn encrypt_block(keys: &[Block; 11], block: &Block) -> Block {
    let t = tables();
    let mut s = *block;
    add_round_key(&mut s, &keys[0]);
    for (round, key) in keys.iter().enumerate().skip(1) {
        sub_bytes(&mut s, &t.sbox);
        shift_rows(&mut s, false);
        if round != 10 {
            mix_columns(&mut s, [2, 3, 1, 1]);
        }
        add_round_key(&mut s, key);
    }
    s
}

fn decrypt_block(keys: &[Block; 11], block: &Block) -> Block {
    let t = tables();
    let mut s = *block;
    add_round_key(&mut s, &keys[10]);
    for round in (0..10).rev() {
        shift_rows(&mut s, true);
        sub_bytes(&mut s, &t.inv_sbox);
        add_round_key(&mut s, &keys[round]);
        if round != 0 {
            mix_columns(&mut s, [14, 11, 13, 9]);
        }
    }
    s
}

/// CBC decryption; None when the length isn't a whole number of blocks or the PKCS#7
/// padding is wrong (a wrong key almost always ends here).
pub fn cbc_decrypt(key: &[u8; 16], iv: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
    if data.is_empty() || data.len() % 16 != 0 {
        return None;
    }
    let keys = expand(key);
    let mut out = Vec::with_capacity(data.len());
    let mut prev = *iv;
    for chunk in data.chunks_exact(16) {
        let block: Block = chunk.try_into().ok()?;
        let mut plain = decrypt_block(&keys, &block);
        for (p, v) in plain.iter_mut().zip(prev) {
            *p ^= v;
        }
        out.extend_from_slice(&plain);
        prev = block;
    }
    let pad = *out.last()? as usize;
    if pad == 0 || pad > 16 || out.len() < pad || out[out.len() - pad..].iter().any(|&b| b as usize != pad) {
        return None;
    }
    out.truncate(out.len() - pad);
    Some(out)
}

/// CBC encryption with PKCS#7 padding (fake browser profiles in tests and the CLI).
pub fn cbc_encrypt(key: &[u8; 16], iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let keys = expand(key);
    let pad = 16 - data.len() % 16;
    let mut padded = data.to_vec();
    padded.extend(std::iter::repeat_n(pad as u8, pad));
    let mut out = Vec::with_capacity(padded.len());
    let mut prev = *iv;
    for chunk in padded.chunks_exact(16) {
        let mut block: Block = chunk.try_into().expect("16 bytes");
        for (b, v) in block.iter_mut().zip(prev) {
            *b ^= v;
        }
        prev = encrypt_block(&keys, &block);
        out.extend_from_slice(&prev);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn the_sbox_is_the_standard_one() {
        let t = tables();
        assert_eq!((t.sbox[0x00], t.sbox[0x01], t.sbox[0x53], t.sbox[0xff]), (0x63, 0x7c, 0xed, 0x16));
        assert_eq!(t.inv_sbox[0x63], 0x00);
    }

    #[test]
    fn fips_197_appendix_b_and_c1() {
        // C.1: key 000102…0f.
        let key: [u8; 16] = hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap();
        let plain: Block = hex("00112233445566778899aabbccddeeff").try_into().unwrap();
        let cipher: Block = hex("69c4e0d86a7b0430d8cdb78070b4c55a").try_into().unwrap();
        let keys = expand(&key);
        assert_eq!(encrypt_block(&keys, &plain), cipher);
        assert_eq!(decrypt_block(&keys, &cipher), plain);
        // B: the worked example.
        let key: [u8; 16] = hex("2b7e151628aed2a6abf7158809cf4f3c").try_into().unwrap();
        let plain: Block = hex("3243f6a8885a308d313198a2e0370734").try_into().unwrap();
        let cipher: Block = hex("3925841d02dc09fbdc118597196a0b32").try_into().unwrap();
        assert_eq!(encrypt_block(&expand(&key), &plain), cipher);
    }

    /// `printf 'hello soundcloud cookie' | openssl enc -aes-128-cbc -K 000102…0f -iv 2020…20`
    #[test]
    fn cbc_matches_openssl() {
        let key: [u8; 16] = hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap();
        let iv = [0x20u8; 16];
        let from_openssl = hex("8fd6bb3d41b20533e4cc9871fd3297c673adbfb632ffcb49104a29e2dad65875");
        assert_eq!(cbc_encrypt(&key, &iv, b"hello soundcloud cookie"), from_openssl);
        assert_eq!(cbc_decrypt(&key, &iv, &from_openssl).as_deref(), Some(&b"hello soundcloud cookie"[..]));
    }

    #[test]
    fn bad_input_is_refused_not_panicked_on() {
        let key = [7u8; 16];
        let iv = [0x20u8; 16];
        assert_eq!(cbc_decrypt(&key, &iv, &[]), None);
        assert_eq!(cbc_decrypt(&key, &iv, &[1; 17]), None);
        // A wrong key leaves bad padding (nearly always).
        let c = cbc_encrypt(&key, &iv, b"0123456789abcdef0123");
        assert_eq!(cbc_decrypt(&key, &iv, &c).as_deref(), Some(&b"0123456789abcdef0123"[..]));
        assert_eq!(cbc_decrypt(&[8u8; 16], &iv, &c), None);
        // Exactly one block of plaintext gets a whole block of padding.
        assert_eq!(cbc_encrypt(&key, &iv, &[9u8; 16]).len(), 32);
    }
}
