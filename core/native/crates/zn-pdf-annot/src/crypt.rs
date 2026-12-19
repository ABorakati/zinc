//! ISO 32000-2 §7.6 Standard Security Handler (`R2–R6`).
//!
//! Supports authentication, decryption, and re-encryption for:
//! - `R2` (40-bit RC4, `/V 1` or `/V 2`)
//! - `R3` (up to 128-bit RC4, `/V 2`)
//! - `R4` (crypt filters `/CF`: `V2` RC4 or `AESV2` AES-128-CBC, `/V 4`)
//! - `R5` (deprecated AES-256-CBC with SHA-256, `/V 5`)
//! - `R6` (AES-256-CBC with Algorithm 2.B SHA-256/384/512 hardened KDF, `/V 5`)
//!
//! Per ISO 32000-2 §7.6.2, callers must NOT decrypt or re-encrypt:
//! - Strings inside the `/Encrypt` dictionary
//! - Strings inside the trailer `/ID` array
//! - The `/Contents` hex byte-range of `/FT /Sig` signature dictionaries.

use std::collections::HashMap;

use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes::{Aes128, Aes256};
use md5::{Digest as _, Md5};
use sha2::{Sha256, Sha384, Sha512};
use unicode_normalization::UnicodeNormalization;
use zn_base::error::{CoreError, CoreResult};

use crate::read::{PdfObject, dict_get};

/// Standard 32-byte padding string used by R2–R4 (ISO 32000-2 §7.6.4.3.2).
pub const PADDING: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08,
    0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68, 0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];

/// Crypt filter method (`/CFM`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptMethod {
    /// `None` or `/Identity`: unencrypted.
    Identity,
    /// `V2`: RC4.
    Rc4,
    /// `AESV2`: AES-128-CBC.
    Aes128,
    /// `AESV3`: AES-256-CBC.
    Aes256,
    /// Any unsupported `/CFM`.
    Unsupported,
}

/// Which password unlocked the PDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthRole {
    Owner,
    User,
}

/// Which kind of stream is being transformed (selects the active crypt filter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind<'a> {
    Normal,
    Metadata,
    EmbeddedFile,
    Named(&'a [u8]),
}

/// Parsed fields of a PDF `/Encrypt` dictionary.
#[derive(Debug, Clone, Default)]
pub struct EncryptDict {
    pub filter: String,
    pub v: i64,
    pub r: i64,
    pub length_bits: i64,
    pub o: Vec<u8>,
    pub u: Vec<u8>,
    pub oe: Vec<u8>,
    pub ue: Vec<u8>,
    pub perms: Vec<u8>,
    pub p: i32,
    pub encrypt_metadata: bool,
    pub crypt_filters: Vec<(Vec<u8>, CryptMethod)>,
    pub stm_f: Vec<u8>,
    pub str_f: Vec<u8>,
    pub ef_f: Vec<u8>,
}

impl EncryptDict {
    /// Parse an `/Encrypt` dictionary from resolved `PdfObject` entries.
    pub(crate) fn from_pdf_dict(dict: &[(String, PdfObject)]) -> Self {
        let filter = dict_get(dict, "Filter")
            .and_then(PdfObject::as_name)
            .unwrap_or_default()
            .to_owned();
        let v = dict_get(dict, "V").and_then(PdfObject::as_i64).unwrap_or(0);
        let r = dict_get(dict, "R").and_then(PdfObject::as_i64).unwrap_or(2);
        let default_len = if v == 5 { 256 } else { 40 };
        let mut length_bits = dict_get(dict, "Length")
            .and_then(PdfObject::as_i64)
            .unwrap_or(default_len);
        if v == 1 {
            length_bits = 40;
        }
        let o = dict_get(dict, "O")
            .and_then(PdfObject::as_bytes)
            .unwrap_or_default()
            .to_vec();
        let u = dict_get(dict, "U")
            .and_then(PdfObject::as_bytes)
            .unwrap_or_default()
            .to_vec();
        let oe = dict_get(dict, "OE")
            .and_then(PdfObject::as_bytes)
            .unwrap_or_default()
            .to_vec();
        let ue = dict_get(dict, "UE")
            .and_then(PdfObject::as_bytes)
            .unwrap_or_default()
            .to_vec();
        let perms = dict_get(dict, "Perms")
            .and_then(PdfObject::as_bytes)
            .unwrap_or_default()
            .to_vec();
        let p = dict_get(dict, "P")
            .and_then(PdfObject::as_i64)
            .unwrap_or(0) as i32;
        let encrypt_metadata = match dict_get(dict, "EncryptMetadata") {
            Some(PdfObject::Bool(b)) => *b,
            _ => true,
        };

        let mut crypt_filters = Vec::new();
        if let Some(cf_dict) = dict_get(dict, "CF").and_then(PdfObject::as_dict) {
            for (name, val) in cf_dict {
                if let Some(fd) = val.as_dict() {
                    let method = match dict_get(fd, "CFM").and_then(PdfObject::as_name) {
                        None | Some("None") => CryptMethod::Identity,
                        Some("V2") => CryptMethod::Rc4,
                        Some("AESV2") => CryptMethod::Aes128,
                        Some("AESV3") => CryptMethod::Aes256,
                        Some(_) => CryptMethod::Unsupported,
                    };
                    if v == 4 {
                        if let Some(cf_len) = dict_get(fd, "Length").and_then(PdfObject::as_i64) {
                            let bits = if cf_len <= 32 { cf_len * 8 } else { cf_len };
                            if bits > length_bits {
                                length_bits = bits;
                            }
                        }
                    }
                    crypt_filters.push((name.as_bytes().to_vec(), method));
                }
            }
        }

        let stm_f = dict_get(dict, "StmF")
            .and_then(PdfObject::as_name)
            .unwrap_or("Identity")
            .as_bytes()
            .to_vec();
        let str_f = dict_get(dict, "StrF")
            .and_then(PdfObject::as_name)
            .unwrap_or("Identity")
            .as_bytes()
            .to_vec();
        let ef_f = dict_get(dict, "EFF")
            .and_then(PdfObject::as_name)
            .unwrap_or_default()
            .as_bytes()
            .to_vec();

        if v == 4 && length_bits == 40 {
            // Default to 128-bit for /V 4 AESV2/StdCF when /Length is omitted.
            let uses_aes = crypt_filters
                .iter()
                .any(|(_, m)| matches!(m, CryptMethod::Aes128 | CryptMethod::Aes256));
            if uses_aes {
                length_bits = 128;
            }
        }

        Self {
            filter,
            v,
            r,
            length_bits,
            o,
            u,
            oe,
            ue,
            perms,
            p,
            encrypt_metadata,
            crypt_filters,
            stm_f,
            str_f,
            ef_f,
        }
    }

    /// Serialize this encryption dict back into a PDF dictionary object (unencrypted).
    #[allow(dead_code)]
    pub(crate) fn to_pdf_dict(&self) -> Vec<(String, PdfObject)> {
        let mut dict = Vec::new();
        dict.push((
            "Filter".to_owned(),
            PdfObject::Name(if self.filter.is_empty() {
                "Standard".to_owned()
            } else {
                self.filter.clone()
            }),
        ));
        dict.push(("V".to_owned(), PdfObject::Int(self.v)));
        dict.push(("R".to_owned(), PdfObject::Int(self.r)));
        if self.v >= 2 {
            dict.push(("Length".to_owned(), PdfObject::Int(self.length_bits)));
        }
        dict.push(("P".to_owned(), PdfObject::Int(self.p as i64)));
        dict.push(("O".to_owned(), PdfObject::Str(self.o.clone())));
        dict.push(("U".to_owned(), PdfObject::Str(self.u.clone())));
        if self.v >= 5 {
            dict.push(("OE".to_owned(), PdfObject::Str(self.oe.clone())));
            dict.push(("UE".to_owned(), PdfObject::Str(self.ue.clone())));
            if !self.perms.is_empty() {
                dict.push(("Perms".to_owned(), PdfObject::Str(self.perms.clone())));
            }
        }
        if self.v >= 4 {
            let mut cf_entries = Vec::new();
            for (name, method) in &self.crypt_filters {
                let cfm = match method {
                    CryptMethod::Identity => "None",
                    CryptMethod::Rc4 => "V2",
                    CryptMethod::Aes128 => "AESV2",
                    CryptMethod::Aes256 => "AESV3",
                    CryptMethod::Unsupported => continue,
                };
                let cf_len = match method {
                    CryptMethod::Aes256 => 32,
                    CryptMethod::Aes128 => 16,
                    CryptMethod::Rc4 => self.length_bits.clamp(40, 128) / 8,
                    CryptMethod::Identity | CryptMethod::Unsupported => 0,
                };
                let mut fd = vec![
                    ("Type".to_owned(), PdfObject::Name("CryptFilter".to_owned())),
                    ("CFM".to_owned(), PdfObject::Name(cfm.to_owned())),
                    ("AuthEvent".to_owned(), PdfObject::Name("DocOpen".to_owned())),
                ];
                if cf_len > 0 {
                    fd.push(("Length".to_owned(), PdfObject::Int(cf_len)));
                }
                cf_entries.push((
                    String::from_utf8_lossy(name).into_owned(),
                    PdfObject::Dict(fd),
                ));
            }
            if !cf_entries.is_empty() {
                dict.push(("CF".to_owned(), PdfObject::Dict(cf_entries)));
            }
            if !self.stm_f.is_empty() {
                dict.push((
                    "StmF".to_owned(),
                    PdfObject::Name(String::from_utf8_lossy(&self.stm_f).into_owned()),
                ));
            }
            if !self.str_f.is_empty() {
                dict.push((
                    "StrF".to_owned(),
                    PdfObject::Name(String::from_utf8_lossy(&self.str_f).into_owned()),
                ));
            }
            if !self.ef_f.is_empty() {
                dict.push((
                    "EFF".to_owned(),
                    PdfObject::Name(String::from_utf8_lossy(&self.ef_f).into_owned()),
                ));
            }
            if !self.encrypt_metadata {
                dict.push(("EncryptMetadata".to_owned(), PdfObject::Bool(false)));
            }
        }
        dict
    }
}

/// Pure-Rust zeroing wrapper for sensitive key material (100% safe Rust).
#[derive(Clone, Debug)]
struct SecretVec(Vec<u8>);

impl SecretVec {
    fn new(v: Vec<u8>) -> Self {
        Self(v)
    }
    fn as_slice(&self) -> &[u8] {
        &self.0
    }
    fn len(&self) -> usize {
        self.0.len()
    }
}

impl Drop for SecretVec {
    fn drop(&mut self) {
        for b in &mut self.0 {
            *b = 0;
        }
    }
}

/// Pure-Rust RC4 stream cipher (encryption == decryption).
pub fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    if key.is_empty() {
        return data.to_vec();
    }
    let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
    let mut j: u8 = 0;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j as usize);
    }
    let mut i: u8 = 0;
    let mut j: u8 = 0;
    let mut out = Vec::with_capacity(data.len());
    for &b in data {
        i = i.wrapping_add(1);
        j = j.wrapping_add(s[i as usize]);
        s.swap(i as usize, j as usize);
        let k = s[s[i as usize].wrapping_add(s[j as usize]) as usize];
        out.push(b ^ k);
    }
    out
}

enum AesCipher {
    A128(Aes128),
    A256(Aes256),
}

impl AesCipher {
    fn new(key: &[u8]) -> Self {
        if key.len() >= 32 {
            Self::A256(Aes256::new(GenericArray::from_slice(&key[..32])))
        } else {
            let mut k = [0u8; 16];
            let n = key.len().min(16);
            k[..n].copy_from_slice(&key[..n]);
            Self::A128(Aes128::new(GenericArray::from_slice(&k)))
        }
    }

    fn encrypt_block(&self, block: &mut [u8; 16]) {
        let ga = GenericArray::from_mut_slice(block);
        match self {
            Self::A128(c) => c.encrypt_block(ga),
            Self::A256(c) => c.encrypt_block(ga),
        }
    }

    fn decrypt_block(&self, block: &mut [u8; 16]) {
        let ga = GenericArray::from_mut_slice(block);
        match self {
            Self::A128(c) => c.decrypt_block(ga),
            Self::A256(c) => c.decrypt_block(ga),
        }
    }
}

/// AES-128/256-CBC encrypt (optional PKCS#7 padding; otherwise zero-pads final partial block).
pub fn aes_cbc_encrypt(key: &[u8], iv: &[u8; 16], data: &[u8], pad: bool) -> Vec<u8> {
    let cipher = AesCipher::new(key);
    let mut buf = data.to_vec();
    if pad {
        let n = 16 - (buf.len() % 16);
        buf.extend(std::iter::repeat_n(n as u8, n));
    } else if buf.len() % 16 != 0 {
        buf.resize(buf.len().div_ceil(16) * 16, 0);
    }
    let mut prev = *iv;
    for chunk in buf.chunks_exact_mut(16) {
        let mut block = [0u8; 16];
        for i in 0..16 {
            block[i] = chunk[i] ^ prev[i];
        }
        cipher.encrypt_block(&mut block);
        chunk.copy_from_slice(&block);
        prev = block;
    }
    buf
}

/// AES-128/256-CBC decrypt (tolerant PKCS#7 unpadding matching PDF viewer behavior).
pub fn aes_cbc_decrypt(key: &[u8], iv: &[u8; 16], data: &[u8], pad: bool) -> Vec<u8> {
    let cipher = AesCipher::new(key);
    let usable = (data.len() / 16) * 16;
    let mut out = Vec::with_capacity(usable);
    let mut prev = *iv;
    for chunk in data[..usable].chunks_exact(16) {
        let mut ct = [0u8; 16];
        ct.copy_from_slice(chunk);
        let mut block = ct;
        cipher.decrypt_block(&mut block);
        for i in 0..16 {
            block[i] ^= prev[i];
        }
        out.extend_from_slice(&block);
        prev = ct;
    }
    if pad {
        if let Some(&last) = out.last() {
            let n = usize::from(last);
            if (1..=16).contains(&n)
                && n <= out.len()
                && out[out.len() - n..].iter().all(|&b| usize::from(b) == n)
            {
                out.truncate(out.len() - n);
            }
        }
    }
    out
}

/// Algorithm for creating synthetic encryption dictionaries (tests & helpers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptAlgorithm {
    Rc4_40,
    Rc4_128,
    Aes128,
    Aes256,
}

#[derive(Debug, Clone)]
struct ResolvedMethods {
    string: CryptMethod,
    stream: CryptMethod,
    embedded_file: CryptMethod,
    named: HashMap<Vec<u8>, CryptMethod>,
}

impl ResolvedMethods {
    fn from_dict(dict: &EncryptDict) -> Self {
        let mut named = HashMap::with_capacity(dict.crypt_filters.len());
        for (name, method) in &dict.crypt_filters {
            named.entry(name.clone()).or_insert(*method);
        }
        let lookup = |name: &[u8]| -> CryptMethod {
            if name.is_empty() || name == b"Identity" {
                CryptMethod::Identity
            } else {
                named.get(name).copied().unwrap_or(CryptMethod::Identity)
            }
        };
        let string = lookup(&dict.str_f);
        let stream = lookup(&dict.stm_f);
        let ef_name = if dict.ef_f.is_empty() {
            &dict.stm_f
        } else {
            &dict.ef_f
        };
        let embedded_file = lookup(ef_name);
        Self {
            string,
            stream,
            embedded_file,
            named,
        }
    }

    fn get(&self, name: &[u8]) -> CryptMethod {
        if name.is_empty() || name == b"Identity" {
            CryptMethod::Identity
        } else {
            self.named.get(name).copied().unwrap_or(CryptMethod::Identity)
        }
    }
}

/// Authenticated ISO 32000-2 `R2–R6` Standard Security Handler.
#[derive(Debug, Clone)]
pub struct SecurityHandler {
    dict: EncryptDict,
    file_key: SecretVec,
    auth: AuthRole,
    methods: ResolvedMethods,
}

impl SecurityHandler {
    /// Authenticate against `dict` and trailer `/ID[0]`.
    ///
    /// When `password` is `None`, the empty string `""` is tried automatically.
    pub fn open(dict: EncryptDict, id0: &[u8], password: Option<&str>) -> CoreResult<Self> {
        if !dict.filter.is_empty() && dict.filter != "Standard" {
            return Err(CoreError::Unsupported(format!(
                "encrypted PDF uses unsupported /Filter /{}",
                dict.filter
            )));
        }
        if !matches!(dict.v, 0 | 1 | 2 | 4 | 5) {
            return Err(CoreError::Unsupported(format!(
                "encrypted PDF uses unsupported /V {}",
                dict.v
            )));
        }
        if let Some(name) = unsupported_filter_in_use(&dict) {
            return Err(CoreError::Unsupported(format!(
                "encrypted PDF uses unsupported crypt filter /{}",
                String::from_utf8_lossy(name)
            )));
        }

        let pw = password.unwrap_or("");
        let (key, auth) = match dict.r {
            2..=4 => {
                let candidates = legacy_password_candidates(pw);
                if let Some(k) = candidates.iter().find_map(|c| owner_key_r4(&dict, id0, c)) {
                    (k, AuthRole::Owner)
                } else if let Some(k) = candidates.iter().find_map(|c| user_key_r4(&dict, id0, c)) {
                    (k, AuthRole::User)
                } else {
                    return Err(CoreError::InvalidInput(
                        "PDF is password-protected: invalid or missing password".to_owned(),
                    ));
                }
            }
            5 | 6 => {
                let candidates = aes256_password_candidates(pw);
                if let Some(k) = first_key_r6(&dict, &candidates, true)? {
                    (k, AuthRole::Owner)
                } else if let Some(k) = first_key_r6(&dict, &candidates, false)? {
                    (k, AuthRole::User)
                } else {
                    return Err(CoreError::InvalidInput(
                        "PDF is password-protected: invalid or missing password".to_owned(),
                    ));
                }
            }
            rev => {
                return Err(CoreError::Unsupported(format!(
                    "encrypted PDF uses unsupported security handler revision {rev}"
                )));
            }
        };

        let methods = ResolvedMethods::from_dict(&dict);
        Ok(Self {
            dict,
            file_key: SecretVec::new(key),
            auth,
            methods,
        })
    }

    /// Create a new Standard Security Handler with deterministic `seed` bytes.
    pub fn create(
        algorithm: CryptAlgorithm,
        user_password: &str,
        owner_password: &str,
        permissions: i32,
        encrypt_metadata: bool,
        id0: &[u8],
        seed: [u8; 32],
    ) -> Self {
        let reserved = if algorithm == CryptAlgorithm::Rc4_40 {
            !0x3F
        } else {
            !0xFFF | 0xC0
        };
        let p = (permissions | reserved) & !0x3;
        let mut dict = EncryptDict {
            filter: "Standard".to_owned(),
            p,
            encrypt_metadata,
            ..Default::default()
        };

        match algorithm {
            CryptAlgorithm::Rc4_40 | CryptAlgorithm::Rc4_128 | CryptAlgorithm::Aes128 => {
                let user = legacy_password(user_password);
                let owner_raw = legacy_password(owner_password);
                let owner = if owner_password.is_empty() {
                    user.clone()
                } else {
                    owner_raw
                };
                match algorithm {
                    CryptAlgorithm::Rc4_40 => {
                        dict.v = 1;
                        dict.r = 2;
                        dict.length_bits = 40;
                        dict.encrypt_metadata = true;
                    }
                    CryptAlgorithm::Rc4_128 => {
                        dict.v = 2;
                        dict.r = 3;
                        dict.length_bits = 128;
                        dict.encrypt_metadata = true;
                    }
                    CryptAlgorithm::Aes128 => {
                        dict.v = 4;
                        dict.r = 4;
                        dict.length_bits = 128;
                        dict.crypt_filters = vec![(b"StdCF".to_vec(), CryptMethod::Aes128)];
                        dict.stm_f = b"StdCF".to_vec();
                        dict.str_f = b"StdCF".to_vec();
                    }
                    CryptAlgorithm::Aes256 => unreachable!(),
                }
                let rk = owner_rc4_key(&dict, &owner, 16);
                let mut o = rc4(&rk, &pad_password(&user));
                if dict.r >= 3 {
                    for i in 1..=19u8 {
                        let k: Vec<u8> = rk.iter().map(|b| b ^ i).collect();
                        o = rc4(&k, &o);
                    }
                }
                dict.o = o;
                let key = file_key_r4(&dict, id0, &user);
                dict.u = u_value_r4(&dict, id0, &key);
                let methods = ResolvedMethods::from_dict(&dict);
                Self {
                    dict,
                    file_key: SecretVec::new(key),
                    auth: AuthRole::Owner,
                    methods,
                }
            }
            CryptAlgorithm::Aes256 => {
                let user = sasl_password(user_password);
                let owner = sasl_password(owner_password);
                dict.v = 5;
                dict.r = 6;
                dict.length_bits = 256;
                dict.crypt_filters = vec![(b"StdCF".to_vec(), CryptMethod::Aes256)];
                dict.stm_f = b"StdCF".to_vec();
                dict.str_f = b"StdCF".to_vec();
                let key = expand_seed(&seed, b"file key", 32);
                let salts = expand_seed(&seed, b"salts", 32);
                let mut u = hash_r6(6, &user, &salts[0..8], &[]);
                u.extend_from_slice(&salts[0..16]);
                let uk = hash_r6(6, &user, &salts[8..16], &[]);
                dict.ue = aes_cbc_encrypt(&uk, &[0u8; 16], &key, false);

                let mut o = hash_r6(6, &owner, &salts[16..24], &u);
                o.extend_from_slice(&salts[16..32]);
                let ok = hash_r6(6, &owner, &salts[24..32], &u);
                dict.oe = aes_cbc_encrypt(&ok, &[0u8; 16], &key, false);

                dict.u = u;
                dict.o = o;

                let mut perms = [0u8; 16];
                perms[..4].copy_from_slice(&p.to_le_bytes());
                perms[4..8].copy_from_slice(&[0xFF; 4]);
                perms[8] = if dict.encrypt_metadata { b'T' } else { b'F' };
                perms[9..12].copy_from_slice(b"adb");
                perms[12..16].copy_from_slice(&expand_seed(&seed, b"perms", 4));
                dict.perms = aes_cbc_encrypt(&key, &[0u8; 16], &perms, false);

                let methods = ResolvedMethods::from_dict(&dict);
                Self {
                    dict,
                    file_key: SecretVec::new(key),
                    auth: AuthRole::Owner,
                    methods,
                }
            }
        }
    }

    pub fn dict(&self) -> &EncryptDict {
        &self.dict
    }

    pub fn auth(&self) -> AuthRole {
        self.auth
    }

    pub fn file_key(&self) -> &[u8] {
        self.file_key.as_slice()
    }

    pub fn encrypts_metadata(&self) -> bool {
        self.dict.encrypt_metadata
    }

    pub fn encrypts_strings(&self) -> bool {
        self.method(None) != CryptMethod::Identity
    }

    fn uses_file_key_directly(&self) -> bool {
        self.dict.v >= 5 || self.dict.r >= 5 || self.file_key.len() == 32
    }

    fn method(&self, stream: Option<StreamKind<'_>>) -> CryptMethod {
        if self.dict.v < 4 {
            return CryptMethod::Rc4;
        }
        match stream {
            None => self.methods.string,
            Some(StreamKind::Normal) => self.methods.stream,
            Some(StreamKind::Metadata) => {
                if self.dict.encrypt_metadata {
                    self.methods.stream
                } else {
                    CryptMethod::Identity
                }
            }
            Some(StreamKind::EmbeddedFile) => self.methods.embedded_file,
            Some(StreamKind::Named(n)) => self.methods.get(n),
        }
    }

    fn object_key(&self, method: CryptMethod, obj_num: u32, gen_num: u16) -> SecretVec {
        if method == CryptMethod::Aes256 && self.uses_file_key_directly() {
            return self.file_key.clone();
        }
        let mut key = self.file_key.as_slice().to_vec();
        if method == CryptMethod::Rc4 && self.dict.v == 4 && key.len() < 16 {
            key.resize(16, 0);
        }
        let mut h = Md5::new();
        h.update(&key);
        h.update(&obj_num.to_le_bytes()[..3]);
        h.update(gen_num.to_le_bytes());
        if matches!(method, CryptMethod::Aes128 | CryptMethod::Aes256) {
            h.update(b"sAlT");
        }
        let mut digest = h.finalize().to_vec();
        digest.truncate((key.len() + 5).min(16));
        SecretVec::new(digest)
    }

    fn apply(
        &self,
        method: CryptMethod,
        obj_num: u32,
        gen_num: u16,
        data: &[u8],
        encrypt: bool,
    ) -> Vec<u8> {
        match method {
            CryptMethod::Identity | CryptMethod::Unsupported => data.to_vec(),
            CryptMethod::Rc4 => {
                let key = self.object_key(method, obj_num, gen_num);
                rc4(key.as_slice(), data)
            }
            CryptMethod::Aes128 | CryptMethod::Aes256 => {
                let key = self.object_key(method, obj_num, gen_num);
                if encrypt {
                    let mut h = Sha256::new();
                    h.update(key.as_slice());
                    h.update(obj_num.to_le_bytes());
                    h.update(gen_num.to_le_bytes());
                    h.update(data);
                    let digest = h.finalize();
                    let mut iv = [0u8; 16];
                    iv.copy_from_slice(&digest[..16]);
                    let mut out = Vec::with_capacity(16 + data.len() + 16);
                    out.extend_from_slice(&iv);
                    out.extend_from_slice(&aes_cbc_encrypt(key.as_slice(), &iv, data, true));
                    out
                } else {
                    if data.len() < 16 {
                        return Vec::new();
                    }
                    let mut iv = [0u8; 16];
                    iv.copy_from_slice(&data[..16]);
                    aes_cbc_decrypt(key.as_slice(), &iv, &data[16..], true)
                }
            }
        }
    }

    pub fn decrypt_string(&self, obj_num: u32, gen_num: u16, data: &[u8]) -> Vec<u8> {
        self.apply(self.method(None), obj_num, gen_num, data, false)
    }

    pub fn encrypt_string(&self, obj_num: u32, gen_num: u16, data: &[u8]) -> Vec<u8> {
        self.apply(self.method(None), obj_num, gen_num, data, true)
    }

    pub fn decrypt_stream(
        &self,
        obj_num: u32,
        gen_num: u16,
        data: &[u8],
        kind: StreamKind<'_>,
    ) -> Vec<u8> {
        self.apply(self.method(Some(kind)), obj_num, gen_num, data, false)
    }

    pub fn encrypt_stream(
        &self,
        obj_num: u32,
        gen_num: u16,
        data: &[u8],
        kind: StreamKind<'_>,
    ) -> Vec<u8> {
        self.apply(self.method(Some(kind)), obj_num, gen_num, data, true)
    }

    /// Recursively decrypt all strings inside an indirect object (leaving `/FT /Sig`
    /// `/Contents` hex payloads untouched per ISO 32000-2 §7.6.2).
    pub(crate) fn decrypt_object_strings(&self, obj_num: u32, gen_num: u16, obj: &mut PdfObject) {
        if !self.encrypts_strings() {
            return;
        }
        self.transform_object_strings(obj_num, gen_num, obj, false);
    }

    /// Recursively encrypt all strings inside an indirect object (leaving `/FT /Sig`
    /// `/Contents` hex payloads untouched per ISO 32000-2 §7.6.2).
    pub(crate) fn encrypt_object_strings(&self, obj_num: u32, gen_num: u16, obj: &mut PdfObject) {
        if !self.encrypts_strings() {
            return;
        }
        self.transform_object_strings(obj_num, gen_num, obj, true);
    }

    fn transform_object_strings(
        &self,
        obj_num: u32,
        gen_num: u16,
        obj: &mut PdfObject,
        encrypt: bool,
    ) {
        match obj {
            PdfObject::Str(bytes) => {
                *bytes = if encrypt {
                    self.encrypt_string(obj_num, gen_num, bytes)
                } else {
                    self.decrypt_string(obj_num, gen_num, bytes)
                };
            }
            PdfObject::Array(items) => {
                for item in items {
                    self.transform_object_strings(obj_num, gen_num, item, encrypt);
                }
            }
            PdfObject::Dict(entries) | PdfObject::Stream { dict: entries, .. } => {
                let is_sig = dict_get(entries, "Type").and_then(PdfObject::as_name) == Some("Sig")
                    || dict_get(entries, "FT").and_then(PdfObject::as_name) == Some("Sig");
                for (key, val) in entries.iter_mut() {
                    if is_sig && key == "Contents" {
                        continue;
                    }
                    self.transform_object_strings(obj_num, gen_num, val, encrypt);
                }
            }
            _ => {}
        }
    }

    /// Detect the `StreamKind` of a stream from its dictionary.
    pub(crate) fn stream_kind(dict: &[(String, PdfObject)]) -> StreamKind<'_> {
        if let Some(name) = dict_get(dict, "Filter").and_then(PdfObject::as_name) {
            if name == "Crypt" {
                let cf_name = dict_get(dict, "DecodeParms")
                    .and_then(PdfObject::as_dict)
                    .and_then(|d| dict_get(d, "Name"))
                    .and_then(PdfObject::as_name)
                    .unwrap_or("Identity");
                return StreamKind::Named(cf_name.as_bytes());
            }
        }
        if let Some(filters) = dict_get(dict, "Filter").and_then(PdfObject::as_array) {
            if let Some((idx, _)) = filters
                .iter()
                .enumerate()
                .find(|(_, f)| f.as_name() == Some("Crypt"))
            {
                let cf_name = dict_get(dict, "DecodeParms")
                    .and_then(PdfObject::as_array)
                    .and_then(|arr| arr.get(idx))
                    .and_then(PdfObject::as_dict)
                    .and_then(|d| dict_get(d, "Name"))
                    .and_then(PdfObject::as_name)
                    .unwrap_or("Identity");
                return StreamKind::Named(cf_name.as_bytes());
            }
        }
        let stype = dict_get(dict, "Type").and_then(PdfObject::as_name);
        match stype {
            Some("Metadata") => StreamKind::Metadata,
            Some("EmbeddedFile") => StreamKind::EmbeddedFile,
            _ => StreamKind::Normal,
        }
    }
}

fn unsupported_filter_in_use(d: &EncryptDict) -> Option<&[u8]> {
    if d.v < 4 {
        return None;
    }
    let ef = if d.ef_f.is_empty() {
        &d.stm_f
    } else {
        &d.ef_f
    };
    [&d.str_f, &d.stm_f, ef]
        .into_iter()
        .map(Vec::as_slice)
        .find(|name| {
            *name != b"Identity"
                && d.crypt_filters
                    .iter()
                    .find(|(n, _)| n.as_slice() == *name)
                    .is_some_and(|(_, m)| *m == CryptMethod::Unsupported)
        })
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn key_len_bytes(d: &EncryptDict) -> usize {
    (d.length_bits.clamp(40, 128) / 8) as usize
}

fn pad_password(pw: &[u8]) -> [u8; 32] {
    let mut out = PADDING;
    let n = pw.len().min(32);
    out[..n].copy_from_slice(&pw[..n]);
    out[n..].copy_from_slice(&PADDING[..32 - n]);
    out
}

const PDFDOC_LOW: [char; 8] = ['˘', 'ˇ', 'ˆ', '˙', '˝', '˛', '˚', '˜'];
const PDFDOC_HIGH: [char; 33] = [
    '•', '†', '‡', '…', '—', '–', 'ƒ', '⁄', '‹', '›', '−', '‰', '„', '“', '”', '‘', '’', '‚', '™',
    'ﬁ', 'ﬂ', 'Ł', 'Œ', 'Š', 'Ÿ', 'Ž', 'ı', 'ł', 'œ', 'š', 'ž', '\u{FFFD}', '€',
];

fn pdfdoc_byte(c: char) -> Option<u8> {
    let find = |table: &[char], base: u8| {
        table
            .iter()
            .position(|&t| t == c && t != '\u{FFFD}')
            .and_then(|i| u8::try_from(i).ok())
            .map(|i| base + i)
    };
    find(&PDFDOC_LOW, 0x18)
        .or_else(|| find(&PDFDOC_HIGH, 0x80))
        .or_else(|| match u32::from(c) {
            0x18..=0x1F | 0x80..=0xA0 => None,
            n => u8::try_from(n).ok(),
        })
}

fn legacy_password(pw: &str) -> Vec<u8> {
    pw.chars()
        .filter_map(|c| {
            if c == '\u{FFFD}' {
                Some(0x9F)
            } else {
                pdfdoc_byte(c)
            }
        })
        .take(32)
        .collect()
}

fn legacy_password_candidates(pw: &str) -> Vec<Vec<u8>> {
    let mut out = vec![legacy_password(pw)];
    if !pw.is_ascii() {
        out.push(pw.bytes().take(32).collect());
    }
    out
}

/// RFC 4013 SASLprep approximation using `unicode-normalization` (NFKC + space/invisible mapping).
fn sasl_password(pw: &str) -> Vec<u8> {
    let mut mapped = String::with_capacity(pw.len());
    for c in pw.chars() {
        match c {
            // Commonly mapped to nothing (RFC 3454 Table B.1 subset)
            '\u{00AD}' | '\u{034F}' | '\u{1806}' | '\u{180B}'..='\u{180D}' | '\u{200B}'..='\u{200D}'
            | '\u{2060}' | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}' => {}
            // Non-ASCII spaces mapped to ASCII space (RFC 3454 Table C.1.2)
            '\u{00A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}'
            | '\u{3000}' => mapped.push(' '),
            other => mapped.push(other),
        }
    }
    let normalized: String = mapped.nfkc().collect();
    let mut bytes = normalized.into_bytes();
    bytes.truncate(127);
    bytes
}

fn aes256_password_candidates(pw: &str) -> Vec<Vec<u8>> {
    let prepared = sasl_password(pw);
    let typed = pw.as_bytes()[..pw.len().min(127)].to_vec();
    if typed == prepared {
        vec![prepared]
    } else {
        vec![prepared, typed]
    }
}

fn expand_seed(seed: &[u8; 32], label: &[u8], n: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut counter = 0u32;
    while out.len() < n {
        let mut h = Sha256::new();
        h.update(seed);
        h.update(label);
        h.update(counter.to_le_bytes());
        out.extend_from_slice(&h.finalize());
        counter = counter.saturating_add(1);
    }
    out.truncate(n);
    out
}

fn file_key_r4(d: &EncryptDict, id0: &[u8], pw: &[u8]) -> Vec<u8> {
    let n = key_len_bytes(d);
    let mut h = Md5::new();
    h.update(pad_password(pw));
    h.update(&d.o[..d.o.len().min(32)]);
    h.update(d.p.to_le_bytes());
    h.update(id0);
    if d.r >= 4 && !d.encrypt_metadata {
        h.update([0xFF; 4]);
    }
    let mut digest = h.finalize().to_vec();
    if d.r >= 3 {
        for _ in 0..50 {
            digest = Md5::digest(&digest[..n]).to_vec();
        }
    }
    digest.truncate(n);
    digest
}

fn u_value_r4(d: &EncryptDict, id0: &[u8], key: &[u8]) -> Vec<u8> {
    if d.r == 2 {
        return rc4(key, &PADDING);
    }
    let mut h = Md5::new();
    h.update(PADDING);
    h.update(id0);
    let mut x = rc4(key, &h.finalize());
    for i in 1..=19u8 {
        let k: Vec<u8> = key.iter().map(|b| b ^ i).collect();
        x = rc4(&k, &x);
    }
    x.extend_from_slice(&[0u8; 16]);
    x
}

fn user_key_r4(d: &EncryptDict, id0: &[u8], pw: &[u8]) -> Option<Vec<u8>> {
    let check = |cand: &EncryptDict| {
        let key = file_key_r4(cand, id0, pw);
        let u = u_value_r4(cand, id0, &key);
        let n = if cand.r == 2 { 32 } else { 16 };
        (cand.u.len() >= n && ct_eq(&u[..n], &cand.u[..n])).then_some(key)
    };
    check(d).or_else(|| {
        if d.r >= 4 && !d.encrypt_metadata {
            let mut alt = d.clone();
            alt.encrypt_metadata = true;
            check(&alt)
        } else {
            None
        }
    })
}

fn owner_rc4_key(d: &EncryptDict, owner_pw: &[u8], hashed: usize) -> Vec<u8> {
    let n = key_len_bytes(d);
    let mut digest = Md5::digest(pad_password(owner_pw)).to_vec();
    if d.r >= 3 {
        for _ in 0..50 {
            let take = hashed.min(digest.len());
            digest = Md5::digest(&digest[..take]).to_vec();
        }
    }
    digest.truncate(n);
    digest
}

fn owner_key_r4(d: &EncryptDict, id0: &[u8], pw: &[u8]) -> Option<Vec<u8>> {
    let n = key_len_bytes(d);
    let mut keys = vec![owner_rc4_key(d, pw, 16)];
    if d.r >= 3 && n < 16 {
        keys.push(owner_rc4_key(d, pw, n));
    }
    for rk in keys {
        let mut user = d.o[..d.o.len().min(32)].to_vec();
        if d.r == 2 {
            user = rc4(&rk, &user);
        } else {
            for i in (0..=19u8).rev() {
                let k: Vec<u8> = rk.iter().map(|b| b ^ i).collect();
                user = rc4(&k, &user);
            }
        }
        if let Some(key) = user_key_r4(d, id0, &user) {
            return Some(key);
        }
    }
    None
}

/// ISO 32000-2 Algorithm 2.B hardened password hash for R5 (SHA-256) and R6 (iterative).
pub(crate) fn hash_r6(r: i64, pw: &[u8], salt: &[u8], udata: &[u8]) -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(pw);
    h.update(salt);
    h.update(udata);
    let mut k = h.finalize().to_vec();
    if r == 5 {
        return k;
    }

    let mut round = 0u32;
    loop {
        let mut k1 = Vec::with_capacity(64 * (pw.len() + k.len() + udata.len()));
        for _ in 0..64 {
            k1.extend_from_slice(pw);
            k1.extend_from_slice(&k);
            k1.extend_from_slice(udata);
        }
        if k.len() < 32 {
            break;
        }
        let key = &k[..16];
        let mut iv = [0u8; 16];
        iv.copy_from_slice(&k[16..32]);
        let e = aes_cbc_encrypt(key, &iv, &k1, false);
        let sum: u32 = e.iter().take(16).map(|&b| u32::from(b)).sum();
        k = match sum % 3 {
            0 => Sha256::digest(&e).to_vec(),
            1 => Sha384::digest(&e).to_vec(),
            _ => Sha512::digest(&e).to_vec(),
        };
        round = round.saturating_add(1);
        let last = e.last().copied().unwrap_or(0);
        if round >= 64 && u32::from(last) <= round - 32 {
            break;
        }
    }
    k.truncate(32);
    k
}

fn first_key_r6(
    d: &EncryptDict,
    candidates: &[Vec<u8>],
    owner: bool,
) -> CoreResult<Option<Vec<u8>>> {
    for pw in candidates {
        if let Some(k) = key_r6(d, pw, owner)? {
            return Ok(Some(k));
        }
    }
    Ok(None)
}

fn key_r6(d: &EncryptDict, pw: &[u8], owner: bool) -> CoreResult<Option<Vec<u8>>> {
    if d.u.len() < 48 || d.o.len() < 48 {
        return Err(CoreError::Unsupported(
            "encrypted PDF /O and /U must be at least 48 bytes for R5/R6".to_owned(),
        ));
    }
    let (hashed, encrypted, udata) = if owner {
        (&d.o[..48], &d.oe, &d.u[..48])
    } else {
        (&d.u[..48], &d.ue, &[][..])
    };
    let verifier = hash_r6(d.r, pw, &hashed[32..40], udata);
    if !ct_eq(&verifier, &hashed[..32]) {
        return Ok(None);
    }
    if encrypted.len() < 32 {
        return Err(CoreError::Unsupported(
            "encrypted PDF /OE or /UE must be at least 32 bytes".to_owned(),
        ));
    }
    let k = hash_r6(d.r, pw, &hashed[40..48], udata);
    let file_key = aes_cbc_decrypt(&k, &[0u8; 16], &encrypted[..32], false);
    Ok(Some(file_key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rc4_known_vector() {
        // RFC 6229 / classic Wiki vector: Key="Key", Plaintext="Plaintext"
        let ct = rc4(b"Key", b"Plaintext");
        assert_eq!(ct, [0xBB, 0xF3, 0x16, 0xE8, 0xD9, 0x40, 0xAF, 0x0A, 0xD3]);
        assert_eq!(rc4(b"Key", &ct), b"Plaintext");
    }

    #[test]
    fn aes_cbc_roundtrip_128_and_256() {
        let iv = [0x11u8; 16];
        let pt = b"Zinc AES-CBC test payload spanning multiple blocks!!";
        for key in [vec![0x22u8; 16], vec![0x33u8; 32]] {
            let ct = aes_cbc_encrypt(&key, &iv, pt, true);
            assert_eq!(aes_cbc_decrypt(&key, &iv, &ct, true), pt);
        }
    }

    #[test]
    fn all_revisions_authenticate_and_roundtrip_data() {
        let id0 = b"0123456789ABCDEF";
        let seed = [0xA5u8; 32];
        for alg in [
            CryptAlgorithm::Rc4_40,
            CryptAlgorithm::Rc4_128,
            CryptAlgorithm::Aes128,
            CryptAlgorithm::Aes256,
        ] {
            let created = SecurityHandler::create(alg, "user123", "owner456", -4, true, id0, seed);
            let opened_user =
                SecurityHandler::open(created.dict().clone(), id0, Some("user123")).unwrap();
            assert_eq!(opened_user.auth(), AuthRole::User);
            let opened_owner =
                SecurityHandler::open(created.dict().clone(), id0, Some("owner456")).unwrap();
            assert_eq!(opened_owner.auth(), AuthRole::Owner);
            assert_eq!(opened_user.file_key(), opened_owner.file_key());
            assert!(SecurityHandler::open(created.dict().clone(), id0, Some("wrong")).is_err());

            let sample = b"Secret annotation comment!";
            let enc_s = created.encrypt_string(7, 0, sample);
            assert_ne!(enc_s, sample);
            assert_eq!(opened_user.decrypt_string(7, 0, &enc_s), sample);

            let enc_st = created.encrypt_stream(8, 0, sample, StreamKind::Normal);
            assert_ne!(enc_st, sample);
            assert_eq!(
                opened_user.decrypt_stream(8, 0, &enc_st, StreamKind::Normal),
                sample
            );
        }
    }
}
