/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! CommonCrypto and friends

use crate::dyld::FunctionExports;
use crate::mem::{ConstVoidPtr, GuestUSize, MutPtr, MutVoidPtr, SafeRead};
use crate::{export_c_func, Environment};
use aes::cipher::{
    generic_array::GenericArray as CipherArray, BlockDecrypt, BlockEncrypt, KeyInit,
};
use aes::{Aes128, Aes192, Aes256};
use digest::Digest;
use md5::Md5;
use sha1::Sha1;
use sha2::digest::generic_array::GenericArray as DigestArray;
use sha2::{Sha224, Sha256, Sha384, Sha512};

/// Historical 32-bit CommonCrypto MD5 context. The state deliberately lives
/// in guest memory: old code copies these structs directly before finalizing.
#[allow(non_camel_case_types)]
#[derive(Copy, Clone)]
#[repr(C, packed)]
struct CC_MD5_CTX {
    hash: [u32; 4],
    /// Length in bits, low word followed by high word (`Nl`, `Nh`).
    count: [u32; 2],
    data: [u8; 64],
    num: i32,
}
unsafe impl SafeRead for CC_MD5_CTX {}

impl CC_MD5_CTX {
    // RFC 1321 section 3.4, for the historical copyable CommonDigest ABI.
    // The existing one-shot API is also the independent test oracle.
    fn compress(hash: &mut [u32; 4], block: &[u8; 64]) {
        const ROT: [[u32; 4]; 4] = [
            [7, 12, 17, 22],
            [5, 9, 14, 20],
            [4, 11, 16, 23],
            [6, 10, 15, 21],
        ];
        const T: [u32; 64] = [
            0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee,
            0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
            0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be,
            0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
            0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa,
            0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
            0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
            0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
            0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c,
            0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
            0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05,
            0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
            0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039,
            0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
            0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
            0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
        ];
        let [mut a, mut b, mut c, mut d] = *hash;
        for (i, t) in T.into_iter().enumerate() {
            let (op, word) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let offset = 4 * word;
            let input = u32::from_le_bytes(block[offset..offset + 4].try_into().unwrap());
            let sum = a.wrapping_add(op).wrapping_add(input).wrapping_add(t);
            let next = b.wrapping_add(sum.rotate_left(ROT[i / 16][i % 4]));
            (a, b, c, d) = (d, next, b, c);
        }
        for (word, step) in hash.iter_mut().zip([a, b, c, d]) {
            *word = word.wrapping_add(step);
        }
    }

    fn len_bits(&self) -> u64 {
        let count = self.count;
        (u64::from(count[1]) << 32) | u64::from(count[0])
    }

    fn update(&mut self, mut input: &[u8]) {
        let old_bits = self.len_bits();
        let new_bits = old_bits.wrapping_add((input.len() as u64).wrapping_mul(8));
        self.count = [new_bits as u32, (new_bits >> 32) as u32];

        let mut used = usize::try_from(self.num).unwrap();
        assert!(used < 64, "invalid MD5 context byte count");
        let mut hash = self.hash;
        let mut block = self.data;
        while !input.is_empty() {
            let take = (64 - used).min(input.len());
            block[used..used + take].copy_from_slice(&input[..take]);
            used += take;
            input = &input[take..];
            if used == 64 {
                Self::compress(&mut hash, &block);
                used = 0;
                block = [0; 64];
            }
        }
        self.hash = hash;
        self.data = block;
        self.num = used as i32;
    }

    fn finish(mut self) -> [u8; 16] {
        let message_bits = self.len_bits();
        let used = usize::try_from(self.num).unwrap();
        assert!(used < 64, "invalid MD5 context byte count");
        let mut padding = vec![0x80];
        padding.resize(1 + (119 - used) % 64, 0);
        padding.extend_from_slice(&message_bits.to_le_bytes());
        self.update(&padding);
        let num = self.num;
        debug_assert_eq!(num, 0);
        self.hash
            .map(u32::to_le_bytes)
            .as_flattened()
            .try_into()
            .unwrap()
    }
}

fn CC_MD5_Init(env: &mut Environment, c: MutPtr<CC_MD5_CTX>) -> i32 {
    env.mem.write(
        c,
        CC_MD5_CTX {
            hash: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476],
            count: [0; 2],
            data: [0; 64],
            num: 0,
        },
    );
    1
}

fn CC_MD5_Update(
    env: &mut Environment,
    c: MutPtr<CC_MD5_CTX>,
    data: ConstVoidPtr,
    len: u32,
) -> i32 {
    let mut ctx = env.mem.read(c);
    let input = if len == 0 {
        &[][..]
    } else {
        env.mem.bytes_at(data.cast(), len)
    };
    ctx.update(input);
    env.mem.write(c, ctx);
    1
}

fn CC_MD5_Final(env: &mut Environment, md: MutPtr<u8>, c: MutPtr<CC_MD5_CTX>) -> i32 {
    let digest = env.mem.read(c).finish();
    env.mem.bytes_at_mut(md, 16).copy_from_slice(&digest);
    1
}

fn CC_MD5(env: &mut Environment, data: ConstVoidPtr, len: u32, md: MutPtr<u8>) -> MutPtr<u8> {
    let mut hasher = Md5::new();
    hasher.update(env.mem.bytes_at(data.cast(), len));
    let digest = hasher.finalize();
    env.mem.bytes_at_mut(md, 16).copy_from_slice(&digest[..]);
    md
}

fn CC_SHA1(env: &mut Environment, data: ConstVoidPtr, len: u32, md: MutPtr<u8>) -> MutPtr<u8> {
    let mut hasher = Sha1::new();
    hasher.update(env.mem.bytes_at(data.cast(), len));
    let digest = hasher.finalize();
    env.mem.bytes_at_mut(md, 20).copy_from_slice(&digest[..]);
    md
}

fn CC_SHA224(env: &mut Environment, data: ConstVoidPtr, len: u32, md: MutPtr<u8>) -> MutPtr<u8> {
    let mut hasher = Sha224::new();
    hasher.update(env.mem.bytes_at(data.cast(), len));
    let digest = hasher.finalize();
    env.mem.bytes_at_mut(md, 28).copy_from_slice(&digest[..]);
    md
}

/// Historical 32-bit CommonCrypto SHA-1 context. The state deliberately lives
/// in guest memory: old code copies these structs directly before finalizing.
#[allow(non_camel_case_types)]
#[derive(Copy, Clone)]
#[repr(C, packed)]
struct CC_SHA1_CTX {
    hash: [u32; 5],
    /// Length in bits, low word followed by high word (`Nl`, `Nh`).
    count: [u32; 2],
    data: [u8; 64],
    num: i32,
}
unsafe impl SafeRead for CC_SHA1_CTX {}

impl CC_SHA1_CTX {
    fn len_bits(&self) -> u64 {
        let count = self.count;
        (u64::from(count[1]) << 32) | u64::from(count[0])
    }

    fn update(&mut self, mut input: &[u8]) {
        let old_bits = self.len_bits();
        let new_bits = old_bits.wrapping_add((input.len() as u64).wrapping_mul(8));
        self.count = [new_bits as u32, (new_bits >> 32) as u32];

        let mut used = usize::try_from(self.num).unwrap();
        let mut hash = self.hash;
        let mut block = self.data;
        while !input.is_empty() {
            let take = (64 - used).min(input.len());
            block[used..used + take].copy_from_slice(&input[..take]);
            used += take;
            input = &input[take..];
            if used == 64 {
                let compressed_block =
                    sha1::digest::core_api::Block::<sha1::Sha1Core>::clone_from_slice(&block);
                sha1::compress(&mut hash, &[compressed_block]);
                used = 0;
                block = [0; 64];
            }
        }
        self.hash = hash;
        self.data = block;
        self.num = used as i32;
    }

    fn finish(mut self) -> [u8; 20] {
        let message_bits = self.len_bits();
        let used = usize::try_from(self.num).unwrap();
        let mut padding = vec![0x80];
        padding.resize(1 + (119 - used) % 64, 0);
        padding.extend_from_slice(&message_bits.to_be_bytes());
        self.update(&padding);
        let num = self.num;
        debug_assert_eq!(num, 0);
        self.hash
            .map(u32::to_be_bytes)
            .as_flattened()
            .try_into()
            .unwrap()
    }
}

fn CC_SHA1_Init(env: &mut Environment, c: MutPtr<CC_SHA1_CTX>) -> i32 {
    env.mem.write(
        c,
        CC_SHA1_CTX {
            hash: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0],
            count: [0; 2],
            data: [0; 64],
            num: 0,
        },
    );
    1
}

fn CC_SHA1_Update(
    env: &mut Environment,
    c: MutPtr<CC_SHA1_CTX>,
    data: ConstVoidPtr,
    len: u32,
) -> i32 {
    let mut ctx = env.mem.read(c);
    let input = if len == 0 {
        &[][..]
    } else {
        env.mem.bytes_at(data.cast(), len)
    };
    ctx.update(input);
    env.mem.write(c, ctx);
    1
}

fn CC_SHA1_Final(env: &mut Environment, md: MutPtr<u8>, c: MutPtr<CC_SHA1_CTX>) -> i32 {
    let digest = env.mem.read(c).finish();
    env.mem.bytes_at_mut(md, 20).copy_from_slice(&digest);
    1
}

fn CC_SHA256(env: &mut Environment, data: ConstVoidPtr, len: u32, md: MutPtr<u8>) -> MutPtr<u8> {
    let mut hasher = Sha256::new();
    hasher.update(env.mem.bytes_at(data.cast(), len));
    let digest = hasher.finalize();
    env.mem.bytes_at_mut(md, 32).copy_from_slice(&digest[..]);
    md
}

fn CC_SHA512(env: &mut Environment, data: ConstVoidPtr, len: u32, md: MutPtr<u8>) -> MutPtr<u8> {
    let mut hasher = Sha512::new();
    hasher.update(env.mem.bytes_at(data.cast(), len));
    let digest = hasher.finalize();
    env.mem.bytes_at_mut(md, 64).copy_from_slice(&digest[..]);
    md
}

/// All state lives in the app's context, so apps can copy it.
#[allow(non_camel_case_types)]
#[repr(C, packed)]
struct CC_SHA256_CTX {
    /// Length in bits, low word first.
    count: [u32; 2],
    hash: [u32; 8],
    wbuf: [u8; 64],
}
unsafe impl SafeRead for CC_SHA256_CTX {}

impl CC_SHA256_CTX {
    fn len_bits(&self) -> u64 {
        let count = self.count;
        (u64::from(count[1]) << 32) | u64::from(count[0])
    }

    fn update(&mut self, mut data: &[u8]) {
        let len_bits = self.len_bits();
        let mut used = (len_bits / 8 % 64) as usize;
        let len_bits = len_bits.wrapping_add(data.len() as u64 * 8);
        self.count = [len_bits as u32, (len_bits >> 32) as u32];

        let mut hash = self.hash;
        let mut wbuf = self.wbuf;
        while !data.is_empty() {
            let n = (64 - used).min(data.len());
            wbuf[used..used + n].copy_from_slice(&data[..n]);
            used += n;
            data = &data[n..];
            if used == 64 {
                sha2::compress256(&mut hash, &[DigestArray::clone_from_slice(&wbuf)]);
                used = 0;
            }
        }
        self.hash = hash;
        self.wbuf = wbuf;
    }

    fn finish(mut self) -> [u8; 32] {
        let len_bits = self.len_bits();
        let used = (len_bits / 8 % 64) as usize;
        let mut padding = vec![0x80];
        padding.resize(1 + (119 - used) % 64, 0);
        padding.extend_from_slice(&len_bits.to_be_bytes());
        self.update(&padding);
        self.hash
            .map(u32::to_be_bytes)
            .as_flattened()
            .try_into()
            .unwrap()
    }
}

fn CC_SHA256_Init(env: &mut Environment, c: MutPtr<CC_SHA256_CTX>) -> i32 {
    let ctx = CC_SHA256_CTX {
        count: [0; 2],
        hash: [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ],
        wbuf: [0; 64],
    };
    env.mem.write(c, ctx);
    1
}

fn CC_SHA256_Update(
    env: &mut Environment,
    c: MutPtr<CC_SHA256_CTX>,
    data: ConstVoidPtr,
    len: u32,
) -> i32 {
    let mut ctx = env.mem.read(c);
    ctx.update(env.mem.bytes_at(data.cast(), len));
    env.mem.write(c, ctx);
    1
}

fn CC_SHA256_Final(env: &mut Environment, md: MutPtr<u8>, c: MutPtr<CC_SHA256_CTX>) -> i32 {
    let digest = env.mem.read(c).finish();
    env.mem.bytes_at_mut(md, 32).copy_from_slice(&digest);
    1
}

fn hmac_digest<D: Digest + Default>(block_size: usize, key: &[u8], data: &[u8]) -> Vec<u8> {
    let normalized_key = if key.len() > block_size {
        D::digest(key).to_vec()
    } else {
        key.to_vec()
    };

    let mut inner_pad = vec![0x36; block_size];
    let mut outer_pad = vec![0x5c; block_size];
    for (idx, byte) in normalized_key.iter().enumerate() {
        inner_pad[idx] ^= byte;
        outer_pad[idx] ^= byte;
    }

    let mut inner = D::new();
    inner.update(&inner_pad);
    inner.update(data);
    let inner_digest = inner.finalize();

    let mut outer = D::new();
    outer.update(&outer_pad);
    outer.update(inner_digest);
    outer.finalize().to_vec()
}

fn CCHmac(
    env: &mut Environment,
    algorithm: u32,
    key: ConstVoidPtr,
    key_length: GuestUSize,
    data: ConstVoidPtr,
    data_length: GuestUSize,
    mac_out: MutVoidPtr,
) {
    // Values from CommonHMAC.h's CCHmacAlgorithm enum.
    const K_CC_HMAC_ALG_SHA1: u32 = 0;
    const K_CC_HMAC_ALG_MD5: u32 = 1;
    const K_CC_HMAC_ALG_SHA256: u32 = 2;
    const K_CC_HMAC_ALG_SHA384: u32 = 3;
    const K_CC_HMAC_ALG_SHA512: u32 = 4;
    const K_CC_HMAC_ALG_SHA224: u32 = 5;

    assert!(!mac_out.is_null());
    assert!(!key.is_null() || key_length == 0);
    assert!(!data.is_null() || data_length == 0);

    let key = if key_length == 0 {
        Vec::new()
    } else {
        env.mem.bytes_at(key.cast(), key_length).to_vec()
    };
    let data = if data_length == 0 {
        Vec::new()
    } else {
        env.mem.bytes_at(data.cast(), data_length).to_vec()
    };
    let digest = match algorithm {
        K_CC_HMAC_ALG_SHA1 => hmac_digest::<Sha1>(64, &key, &data),
        K_CC_HMAC_ALG_MD5 => hmac_digest::<Md5>(64, &key, &data),
        K_CC_HMAC_ALG_SHA256 => hmac_digest::<Sha256>(64, &key, &data),
        K_CC_HMAC_ALG_SHA384 => hmac_digest::<Sha384>(128, &key, &data),
        K_CC_HMAC_ALG_SHA512 => hmac_digest::<Sha512>(128, &key, &data),
        K_CC_HMAC_ALG_SHA224 => hmac_digest::<Sha224>(64, &key, &data),
        _ => panic!("Unsupported CCHmac algorithm {algorithm}"),
    };
    env.mem
        .bytes_at_mut(mac_out.cast(), digest.len().try_into().unwrap())
        .copy_from_slice(&digest);
}

type CCCryptorStatus = i32;
const K_CC_SUCCESS: CCCryptorStatus = 0;
const K_CC_PARAM_ERROR: CCCryptorStatus = -4300;
const K_CC_BUFFER_TOO_SMALL: CCCryptorStatus = -4301;
const K_CC_ALIGNMENT_ERROR: CCCryptorStatus = -4303;
const K_CC_DECODE_ERROR: CCCryptorStatus = -4304;
const K_CC_UNIMPLEMENTED: CCCryptorStatus = -4305;

const K_CC_ENCRYPT: u32 = 0;
const K_CC_DECRYPT: u32 = 1;
const K_CC_ALGORITHM_AES128: u32 = 0;
const K_CC_OPTION_PKCS7_PADDING: u32 = 1;
const K_CC_OPTION_ECB_MODE: u32 = 2;
const AES_BLOCK_SIZE: usize = 16;

fn aes_crypt<C>(
    key: &[u8],
    iv: &[u8; AES_BLOCK_SIZE],
    input: &[u8],
    encrypt: bool,
    ecb: bool,
    pkcs7: bool,
) -> Result<Vec<u8>, CCCryptorStatus>
where
    C: BlockEncrypt + BlockDecrypt + KeyInit,
{
    let cipher = C::new_from_slice(key).map_err(|_| K_CC_PARAM_ERROR)?;
    if !encrypt && (input.is_empty() || !input.len().is_multiple_of(AES_BLOCK_SIZE)) {
        return Err(K_CC_ALIGNMENT_ERROR);
    }

    let mut output = input.to_vec();
    if encrypt {
        if pkcs7 {
            let padding = AES_BLOCK_SIZE - output.len() % AES_BLOCK_SIZE;
            output.resize(output.len() + padding, padding as u8);
        } else if !output.len().is_multiple_of(AES_BLOCK_SIZE) {
            return Err(K_CC_ALIGNMENT_ERROR);
        }

        let mut previous = *iv;
        for chunk in output.chunks_exact_mut(AES_BLOCK_SIZE) {
            if !ecb {
                for (byte, previous_byte) in chunk.iter_mut().zip(previous) {
                    *byte ^= previous_byte;
                }
            }
            let block = CipherArray::from_mut_slice(chunk);
            cipher.encrypt_block(block);
            if !ecb {
                previous.copy_from_slice(chunk);
            }
        }
    } else {
        let mut previous = *iv;
        for chunk in output.chunks_exact_mut(AES_BLOCK_SIZE) {
            let mut encrypted_block = [0u8; AES_BLOCK_SIZE];
            encrypted_block.copy_from_slice(chunk);
            let block = CipherArray::from_mut_slice(chunk);
            cipher.decrypt_block(block);
            if !ecb {
                for (byte, previous_byte) in chunk.iter_mut().zip(previous) {
                    *byte ^= previous_byte;
                }
                previous = encrypted_block;
            }
        }
        if pkcs7 {
            let Some(&padding) = output.last() else {
                return Err(K_CC_DECODE_ERROR);
            };
            let padding = padding as usize;
            if padding == 0
                || padding > AES_BLOCK_SIZE
                || output.len() < padding
                || !output[output.len() - padding..]
                    .iter()
                    .all(|&byte| byte as usize == padding)
            {
                return Err(K_CC_DECODE_ERROR);
            }
            output.truncate(output.len() - padding);
        }
    }
    Ok(output)
}

#[allow(clippy::too_many_arguments)]
fn CCCrypt(
    env: &mut Environment,
    operation: u32,
    algorithm: u32,
    options: u32,
    key: ConstVoidPtr,
    key_length: u32,
    iv: ConstVoidPtr,
    data_in: ConstVoidPtr,
    data_in_length: u32,
    data_out: MutVoidPtr,
    data_out_available: u32,
    data_out_moved: MutPtr<u32>,
) -> CCCryptorStatus {
    if !data_out_moved.is_null() {
        env.mem.write(data_out_moved, 0);
    }
    if algorithm != K_CC_ALGORITHM_AES128
        || !matches!(operation, K_CC_ENCRYPT | K_CC_DECRYPT)
        || options & !(K_CC_OPTION_PKCS7_PADDING | K_CC_OPTION_ECB_MODE) != 0
    {
        return K_CC_UNIMPLEMENTED;
    }
    if key.is_null() || data_out.is_null() || (data_in.is_null() && data_in_length != 0) {
        return K_CC_PARAM_ERROR;
    }

    let key = env.mem.bytes_at(key.cast(), key_length).to_vec();
    let input = if data_in_length == 0 {
        Vec::new()
    } else {
        env.mem.bytes_at(data_in.cast(), data_in_length).to_vec()
    };
    let iv = if iv.is_null() {
        [0; AES_BLOCK_SIZE]
    } else {
        env.mem
            .bytes_at(iv.cast(), AES_BLOCK_SIZE as u32)
            .try_into()
            .unwrap()
    };
    let encrypt = operation == K_CC_ENCRYPT;
    let ecb = options & K_CC_OPTION_ECB_MODE != 0;
    let pkcs7 = options & K_CC_OPTION_PKCS7_PADDING != 0;
    let result = match key.len() {
        16 => aes_crypt::<Aes128>(&key, &iv, &input, encrypt, ecb, pkcs7),
        24 => aes_crypt::<Aes192>(&key, &iv, &input, encrypt, ecb, pkcs7),
        32 => aes_crypt::<Aes256>(&key, &iv, &input, encrypt, ecb, pkcs7),
        _ => return K_CC_PARAM_ERROR,
    };
    let output = match result {
        Ok(output) => output,
        Err(status) => return status,
    };
    if output.len() > data_out_available as usize {
        return K_CC_BUFFER_TOO_SMALL;
    }
    env.mem
        .bytes_at_mut(data_out.cast(), output.len().try_into().unwrap())
        .copy_from_slice(&output);
    if !data_out_moved.is_null() {
        env.mem
            .write(data_out_moved, output.len().try_into().unwrap());
    }
    K_CC_SUCCESS
}

// CommonCryptor handles are opaque and scoped to one emulated process.
// Keep only a partial block (and the final padded decryption block).
#[derive(Default)]
pub(super) struct Streams(std::collections::HashMap<u32, Stream>);

struct Stream {
    key: Vec<u8>,
    iv: [u8; AES_BLOCK_SIZE],
    pending: Vec<u8>,
    encrypt: bool,
    ecb: bool,
    padded: bool,
    finished: bool,
}

#[allow(clippy::too_many_arguments)]
fn CCCryptorCreate(
    env: &mut Environment,
    operation: u32,
    algorithm: u32,
    options: u32,
    key: ConstVoidPtr,
    length: u32,
    iv: ConstVoidPtr,
    result: MutPtr<MutVoidPtr>,
) -> CCCryptorStatus {
    if result.is_null() || key.is_null() || !matches!(length, 16 | 24 | 32) || operation > 1 {
        return K_CC_PARAM_ERROR;
    }
    if algorithm != K_CC_ALGORITHM_AES128 || options & !3 != 0 {
        return K_CC_UNIMPLEMENTED;
    }
    let mut state = Stream {
        key: env.mem.bytes_at(key.cast(), length).to_vec(),
        iv: [0; AES_BLOCK_SIZE],
        pending: Vec::new(),
        encrypt: operation == K_CC_ENCRYPT,
        ecb: options & K_CC_OPTION_ECB_MODE != 0,
        padded: options & K_CC_OPTION_PKCS7_PADDING != 0,
        finished: false,
    };
    if !iv.is_null() && !state.ecb {
        state
            .iv
            .copy_from_slice(env.mem.bytes_at(iv.cast(), AES_BLOCK_SIZE as u32));
    }
    let handle = env.mem.alloc(4);
    env.libc_state.streams.0.insert(handle.to_bits(), state);
    env.mem.write(result, handle);
    K_CC_SUCCESS
}

fn CCCryptorRelease(env: &mut Environment, handle: MutVoidPtr) -> CCCryptorStatus {
    if env.libc_state.streams.0.remove(&handle.to_bits()).is_none() {
        return K_CC_PARAM_ERROR;
    }
    env.mem.free(handle);
    K_CC_SUCCESS
}

fn CCCryptorReset(env: &mut Environment, handle: MutVoidPtr, iv: ConstVoidPtr) -> CCCryptorStatus {
    let Some(s) = env.libc_state.streams.0.get_mut(&handle.to_bits()) else {
        return K_CC_PARAM_ERROR;
    };
    if iv.is_null() || s.ecb {
        s.iv.fill(0);
    } else {
        s.iv.copy_from_slice(env.mem.bytes_at(iv.cast(), AES_BLOCK_SIZE as u32));
    }
    s.pending.clear();
    s.finished = false;
    K_CC_SUCCESS
}

impl Stream {
    fn process(
        &mut self,
        input: &[u8],
        capacity: usize,
        last: bool,
    ) -> Result<Vec<u8>, CCCryptorStatus> {
        if self.finished {
            return Err(K_CC_PARAM_ERROR);
        }
        let mut combined = self.pending.clone();
        combined.extend_from_slice(input);
        let count = if last {
            combined.len()
        } else {
            let hold = usize::from(!self.encrypt && self.padded);
            combined.len().saturating_sub(hold) / AES_BLOCK_SIZE * AES_BLOCK_SIZE
        };
        if !last && count > capacity {
            return Err(K_CC_BUFFER_TOO_SMALL);
        }
        let bytes = &combined[..count];
        let pad = last && self.padded;
        let output = if count == 0 && !pad {
            Vec::new()
        } else {
            match self.key.len() {
                16 => aes_crypt::<Aes128>(&self.key, &self.iv, bytes, self.encrypt, self.ecb, pad),
                24 => aes_crypt::<Aes192>(&self.key, &self.iv, bytes, self.encrypt, self.ecb, pad),
                32 => aes_crypt::<Aes256>(&self.key, &self.iv, bytes, self.encrypt, self.ecb, pad),
                _ => return Err(K_CC_PARAM_ERROR),
            }?
        };
        if output.len() > capacity {
            return Err(K_CC_BUFFER_TOO_SMALL);
        }
        if !self.ecb && !last && count != 0 {
            let blocks = if self.encrypt { &output[..] } else { bytes };
            self.iv.copy_from_slice(&blocks[count - AES_BLOCK_SIZE..]);
        }
        self.pending.clear();
        self.pending.extend_from_slice(&combined[count..]);
        self.finished = last;
        Ok(output)
    }
}

fn stream_write(
    env: &mut Environment,
    handle: MutVoidPtr,
    input: Option<(ConstVoidPtr, u32)>,
    dest: MutVoidPtr,
    capacity: u32,
    moved: MutPtr<u32>,
) -> CCCryptorStatus {
    if !moved.is_null() {
        env.mem.write(moved, 0);
    }
    let Some(s) = env.libc_state.streams.0.get_mut(&handle.to_bits()) else {
        return K_CC_PARAM_ERROR;
    };
    if dest.is_null() && capacity != 0 {
        return K_CC_PARAM_ERROR;
    }
    let bytes = match input {
        None | Some((_, 0)) => &[][..],
        Some((p, _)) if p.is_null() => return K_CC_PARAM_ERROR,
        Some((p, n)) => env.mem.bytes_at(p.cast(), n),
    };
    match s.process(bytes, capacity as usize, input.is_none()) {
        Err(e) => e,
        Ok(output) => {
            let n = output.len() as u32;
            if n != 0 {
                env.mem
                    .bytes_at_mut(dest.cast(), n)
                    .copy_from_slice(&output);
            }
            if !moved.is_null() {
                env.mem.write(moved, n);
            }
            K_CC_SUCCESS
        }
    }
}

fn CCCryptorUpdate(
    env: &mut Environment,
    handle: MutVoidPtr,
    input: ConstVoidPtr,
    n: u32,
    dest: MutVoidPtr,
    capacity: u32,
    moved: MutPtr<u32>,
) -> CCCryptorStatus {
    stream_write(env, handle, Some((input, n)), dest, capacity, moved)
}

fn CCCryptorFinal(
    env: &mut Environment,
    handle: MutVoidPtr,
    dest: MutVoidPtr,
    capacity: u32,
    moved: MutPtr<u32>,
) -> CCCryptorStatus {
    stream_write(env, handle, None, dest, capacity, moved)
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(CC_MD5_Init(_)),
    export_c_func!(CC_MD5_Update(_, _, _)),
    export_c_func!(CC_MD5_Final(_, _)),
    export_c_func!(CC_MD5(_, _, _)),
    export_c_func!(CC_SHA1(_, _, _)),
    export_c_func!(CC_SHA224(_, _, _)),
    export_c_func!(CC_SHA1_Init(_)),
    export_c_func!(CC_SHA1_Update(_, _, _)),
    export_c_func!(CC_SHA1_Final(_, _)),
    export_c_func!(CC_SHA256(_, _, _)),
    export_c_func!(CC_SHA512(_, _, _)),
    export_c_func!(CC_SHA256_Init(_)),
    export_c_func!(CC_SHA256_Update(_, _, _)),
    export_c_func!(CC_SHA256_Final(_, _)),
    export_c_func!(CCHmac(_, _, _, _, _, _)),
    export_c_func!(CCCryptorCreate(_, _, _, _, _, _, _)),
    export_c_func!(CCCryptorUpdate(_, _, _, _, _, _)),
    export_c_func!(CCCryptorFinal(_, _, _, _)),
    export_c_func!(CCCryptorReset(_, _)),
    export_c_func!(CCCryptorRelease(_)),
    export_c_func!(CCCrypt(_, _, _, _, _, _, _, _, _, _, _)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase28_stream_matches_one_shot_across_chunk_boundaries() {
        for ecb in [false, true] {
            for padded in [false, true] {
                let plain = (0..if padded { 53u8 } else { 64u8 }).collect::<Vec<_>>();
                let iv = [7; 16];
                let key = vec![11; 16];
                let cipher = aes_crypt::<Aes128>(&key, &iv, &plain, true, ecb, padded).unwrap();
                for encrypt in [true, false] {
                    let (src, expected) = if encrypt {
                        (&plain, &cipher)
                    } else {
                        (&cipher, &plain)
                    };
                    for size in [1, 15, 16, 17, 31, 32, 64] {
                        let mut s = Stream {
                            key: key.clone(),
                            iv,
                            pending: vec![],
                            encrypt,
                            ecb,
                            padded,
                            finished: false,
                        };
                        assert_eq!(s.process(src, 0, false), Err(K_CC_BUFFER_TOO_SMALL));
                        let mut output = vec![];
                        for part in src.chunks(size) {
                            output.extend(s.process(part, 128, false).unwrap());
                            assert!(s.pending.len() <= 16);
                        }
                        output.extend(s.process(&[], 128, true).unwrap());
                        assert_eq!(&output, expected);
                    }
                }
            }
        }
    }

    #[test]
    fn phase28_stream_guest_handle_reset_release_and_retry() {
        let env = &mut Environment::new_fake_for_test();
        let bytes = env.mem.alloc(128);
        env.mem.bytes_at_mut(bytes.cast(), 128).fill(3);
        let slot: MutPtr<MutVoidPtr> = env.mem.alloc(4).cast();
        let moved: MutPtr<u32> = env.mem.alloc(4).cast();
        let input = bytes.cast_const();
        assert_eq!(CCCryptorCreate(env, 0, 0, 1, input, 16, input, slot), 0);
        let h = env.mem.read(slot);
        let dest = (bytes.cast::<u8>() + 64).cast();
        for _ in 0..2 {
            assert_eq!(CCCryptorUpdate(env, h, input, 16, dest, 16, moved), 0);
            assert_eq!(env.mem.read(moved), 16);
            assert_eq!(
                CCCryptorFinal(env, h, dest, 15, moved),
                K_CC_BUFFER_TOO_SMALL
            );
            assert_eq!(env.mem.read(moved), 0);
            assert_eq!(CCCryptorFinal(env, h, dest, 16, moved), 0);
            assert_eq!(env.mem.read(moved), 16);
            assert_eq!(CCCryptorReset(env, h, input), 0);
        }
        assert_eq!(CCCryptorRelease(env, h), 0);
        assert_eq!(CCCryptorRelease(env, h), K_CC_PARAM_ERROR);
    }
    #[test]
    fn phase28_incremental_digest_survives_guest_copy_and_independent_final() {
        assert_eq!(std::mem::size_of::<CC_MD5_CTX>(), 92);
        let env = &mut Environment::new_fake_for_test();
        let ctx = env.mem.alloc(92).cast::<CC_MD5_CTX>();
        let copy = env.mem.alloc(92).cast::<CC_MD5_CTX>();
        let input = env.mem.alloc(201).cast::<u8>();
        let md = env.mem.alloc(16).cast::<u8>();
        let bytes: Vec<u8> = (0..201).map(|i| (i * 71) as u8).collect();
        env.mem.bytes_at_mut(input, 201).copy_from_slice(&bytes);
        for n in [0u32, 1, 55, 56, 63, 64, 65, 119, 120, 127, 128, 133, 200] {
            assert_eq!(CC_MD5_Init(env, ctx), 1);
            let mid = n / 2;
            assert_eq!(CC_MD5_Update(env, ctx, input.cast_const().cast(), mid), 1);
            assert_eq!(CC_MD5_Update(env, ctx, (input + mid).cast_const().cast(), n - mid), 1);
            let state = env.mem.read(ctx);
            env.mem.write(copy, state);
            assert_eq!(CC_MD5_Final(env, md, copy), 1);
            assert_eq!(env.mem.bytes_at(md, 16), &Md5::digest(&bytes[..n as usize])[..]);
            assert_eq!(CC_MD5_Update(env, ctx, (input + n).cast_const().cast(), 1), 1);
            assert_eq!(CC_MD5_Final(env, md, ctx), 1);
            assert_eq!(env.mem.bytes_at(md, 16), &Md5::digest(&bytes[..=n as usize])[..]);
        }
    }

    #[test]
    fn incremental_sha1_uses_guest_copyable_historical_context() {
        assert_eq!(std::mem::size_of::<CC_SHA1_CTX>(), 96);
        let mut env = Environment::new_fake_for_test();
        let ctx = env
            .mem
            .alloc(std::mem::size_of::<CC_SHA1_CTX>() as u32)
            .cast();
        let copy = env
            .mem
            .alloc(std::mem::size_of::<CC_SHA1_CTX>() as u32)
            .cast();
        let data = env.mem.alloc(3).cast::<u8>();
        env.mem.bytes_at_mut(data, 3).copy_from_slice(b"abc");
        let digest = env.mem.alloc(20).cast::<u8>();

        assert_eq!(CC_SHA1_Init(&mut env, ctx), 1);
        assert_eq!(
            CC_SHA1_Update(&mut env, ctx, data.cast_const().cast(), 1),
            1
        );
        let copied_context = env.mem.read(ctx);
        env.mem.write(copy, copied_context);
        assert_eq!(
            CC_SHA1_Update(&mut env, copy, (data + 1).cast_const().cast(), 2),
            1
        );
        assert_eq!(CC_SHA1_Final(&mut env, digest, copy), 1);
        assert_eq!(
            env.mem.bytes_at(digest, 20),
            &[
                0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a, 0xba, 0x3e, 0x25, 0x71, 0x78, 0x50,
                0xc2, 0x6c, 0x9c, 0xd0, 0xd8, 0x9d,
            ]
        );
    }

    #[test]
    fn one_shot_sha224_matches_standard_vector() {
        let mut env = Environment::new_fake_for_test();
        let data = env.mem.alloc(3).cast::<u8>();
        env.mem.bytes_at_mut(data, 3).copy_from_slice(b"abc");
        let digest = env.mem.alloc(28).cast::<u8>();
        assert_eq!(
            CC_SHA224(&mut env, data.cast_const().cast(), 3, digest),
            digest
        );
        assert_eq!(
            env.mem.bytes_at(digest, 28),
            &[
                0x23, 0x09, 0x7d, 0x22, 0x34, 0x05, 0xd8, 0x22, 0x86, 0x42, 0xa4, 0x77, 0xbd, 0xa2,
                0x55, 0xb3, 0x2a, 0xad, 0xbc, 0xe4, 0xbd, 0xa0, 0xb3, 0xf7, 0xe3, 0x6c, 0x9d, 0xa7,
            ]
        );
    }
    #[test]
    fn one_shot_sha512_matches_standard_vector() {
        let mut env = Environment::new_fake_for_test();
        let data = env.mem.alloc(3).cast::<u8>();
        env.mem.bytes_at_mut(data, 3).copy_from_slice(b"abc");
        let digest = env.mem.alloc(64).cast::<u8>();
        assert_eq!(
            CC_SHA512(&mut env, data.cast_const().cast(), 3, digest),
            digest
        );
        assert_eq!(
            env.mem.bytes_at(digest, 64),
            &[
                0xdd, 0xaf, 0x35, 0xa1, 0x93, 0x61, 0x7a, 0xba, 0xcc, 0x41, 0x73, 0x49, 0xae,
                0x20, 0x41, 0x31, 0x12, 0xe6, 0xfa, 0x4e, 0x89, 0xa9, 0x7e, 0xa2, 0x0a, 0x9e,
                0xee, 0xe6, 0x4b, 0x55, 0xd3, 0x9a, 0x21, 0x92, 0x99, 0x2a, 0x27, 0x4f, 0xc1,
                0xa8, 0x36, 0xba, 0x3c, 0x23, 0xa3, 0xfe, 0xeb, 0xbd, 0x45, 0x4d, 0x44, 0x23,
                0x64, 0x3c, 0xe8, 0x0e, 0x2a, 0x9a, 0xc9, 0x4f, 0xa5, 0x4c, 0xa4, 0x9f,
            ]
        );
    }
}
