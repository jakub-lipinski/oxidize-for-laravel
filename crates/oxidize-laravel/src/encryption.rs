//! Laravel's encrypter, wire-compatible with `Illuminate\Encryption\Encrypter`.
//!
//! A payload is `base64(json({"iv","value","mac","tag"}))` where `iv`, `value` and `tag` are
//! base64. CBC payloads carry `mac = hex(hmac_sha256(iv . value, key))` over the base64
//! strings and an empty `tag`. GCM payloads carry the 16-byte tag and an empty `mac`.
//! See `Illuminate/Encryption/Encrypter.php` and `fixtures/encrypter.json`.

use std::fmt;
use std::str::FromStr;

use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{
    BlockCipherDecrypt, BlockCipherEncrypt, BlockModeDecrypt, BlockModeEncrypt, KeyIvInit,
};
use aes::{Aes128, Aes256};
use aes_gcm::aead::{AeadInOut, KeyInit, Nonce, Tag};
use aes_gcm::{Aes128Gcm, Aes256Gcm};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use hmac::{Hmac, Mac};
use serde::Serialize;
use serde_json::Value;
use sha2::Sha256;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::php_serde::{self, PhpValue};

const GCM_TAG_SIZE: usize = 16;

/// A cipher Laravel supports (`Encrypter::$supportedCiphers`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cipher {
    Aes128Cbc,
    Aes256Cbc,
    Aes128Gcm,
    Aes256Gcm,
}

impl Cipher {
    /// The cipher Laravel 13's `config/app.php` hardcodes.
    pub const DEFAULT: Self = Self::Aes256Cbc;

    /// The name as Laravel spells it in `$supportedCiphers`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Aes128Cbc => "aes-128-cbc",
            Self::Aes256Cbc => "aes-256-cbc",
            Self::Aes128Gcm => "aes-128-gcm",
            Self::Aes256Gcm => "aes-256-gcm",
        }
    }

    pub const fn key_size(self) -> usize {
        match self {
            Self::Aes128Cbc | Self::Aes128Gcm => 16,
            Self::Aes256Cbc | Self::Aes256Gcm => 32,
        }
    }

    /// `openssl_cipher_iv_length()` for the cipher.
    pub const fn iv_size(self) -> usize {
        if self.is_aead() { 12 } else { 16 }
    }

    pub const fn is_aead(self) -> bool {
        matches!(self, Self::Aes128Gcm | Self::Aes256Gcm)
    }
}

impl FromStr for Cipher {
    type Err = KeyError;

    /// Case-insensitive, like PHP's `strtolower($cipher)` lookups.
    fn from_str(name: &str) -> Result<Self, Self::Err> {
        [
            Self::Aes128Cbc,
            Self::Aes256Cbc,
            Self::Aes128Gcm,
            Self::Aes256Gcm,
        ]
        .into_iter()
        .find(|cipher| cipher.name().eq_ignore_ascii_case(name))
        .ok_or_else(|| KeyError::UnsupportedCipher(name.to_owned()))
    }
}

impl fmt::Display for Cipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The application key, its cipher, and the previous keys tried when decrypting.
#[derive(Clone)]
pub struct AppKey {
    cipher: Cipher,
    /// The current key first, then the previous keys in order.
    keys: Vec<Zeroizing<Vec<u8>>>,
}

impl AppKey {
    /// Builds the key from the values PHP reads: `APP_KEY`, the cipher, and `APP_PREVIOUS_KEYS`.
    ///
    /// Laravel PHP 13 hardcodes the cipher in `config/app.php` and has no `APP_CIPHER`, so `None`
    /// means [`Cipher::DEFAULT`]. `APP_PREVIOUS_KEYS` is comma separated, as in
    /// `config/app.php` (`array_filter(explode(',', ...))`).
    pub fn from_env(
        app_key: &str,
        app_cipher: Option<&str>,
        app_previous_keys: Option<&str>,
    ) -> Result<Self, KeyError> {
        let cipher = match app_cipher {
            Some(name) => name.parse()?,
            None => Cipher::DEFAULT,
        };

        // array_filter() also drops "0", which is falsy in PHP...
        let previous: Vec<&str> = app_previous_keys
            .unwrap_or_default()
            .split(',')
            .filter(|key| !key.is_empty() && *key != "0")
            .collect();

        Self::new(cipher, app_key, &previous)
    }

    /// Builds the key from key strings as they appear in `APP_KEY`: `base64:...` or raw bytes.
    pub fn new(cipher: Cipher, key: &str, previous_keys: &[&str]) -> Result<Self, KeyError> {
        let current = parse_key(cipher, key).map_err(|error| match error {
            KeyError::Empty => KeyError::Missing,
            error => error,
        })?;

        let previous = previous_keys.iter().enumerate().map(|(index, key)| {
            parse_key(cipher, key).map_err(|_| KeyError::InvalidPreviousKey {
                position: index + 1,
            })
        });

        Ok(Self {
            cipher,
            keys: std::iter::once(Ok(current))
                .chain(previous)
                .collect::<Result<_, _>>()?,
        })
    }

    pub const fn cipher(&self) -> Cipher {
        self.cipher
    }

    /// The raw bytes of the current key.
    pub fn current(&self) -> &[u8] {
        &self.keys[0]
    }

    /// The raw bytes of every key: the current key, then the previous keys. This is the order
    /// of `Encrypter::getAllKeys()`.
    pub fn all(&self) -> impl Iterator<Item = &[u8]> {
        self.keys.iter().map(|key| key.as_slice())
    }
}

impl fmt::Debug for AppKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppKey")
            .field("cipher", &self.cipher)
            .field("previous_keys", &(self.keys.len() - 1))
            .finish_non_exhaustive()
    }
}

/// `EncryptionServiceProvider::parseKey()` followed by `Encrypter::supported()`.
fn parse_key(cipher: Cipher, key: &str) -> Result<Zeroizing<Vec<u8>>, KeyError> {
    if key.is_empty() {
        return Err(KeyError::Empty);
    }

    let bytes = Zeroizing::new(match key.strip_prefix("base64:") {
        Some(encoded) => BASE64
            .decode(encoded)
            .map_err(|_| KeyError::InvalidBase64)?,
        None => key.as_bytes().to_vec(),
    });

    if bytes.len() != cipher.key_size() {
        return Err(KeyError::InvalidLength {
            cipher,
            length: bytes.len(),
        });
    }

    Ok(bytes)
}

/// Encrypts and decrypts payloads exactly like `Illuminate\Encryption\Encrypter`.
#[derive(Debug, Clone)]
pub struct PhpEncrypter {
    key: AppKey,
}

impl PhpEncrypter {
    pub const fn new(key: AppKey) -> Self {
        Self { key }
    }

    pub const fn key(&self) -> &AppKey {
        &self.key
    }

    /// `Crypt::encryptString()`: encrypts the bytes as they are.
    pub fn encrypt_string(&self, value: impl AsRef<[u8]>) -> Result<String, EncryptError> {
        let cipher = self.key.cipher();
        let key = self.key.current();

        let mut iv = vec![0; cipher.iv_size()];
        getrandom::fill(&mut iv).map_err(EncryptError::Random)?;

        let (ciphertext, tag) = match cipher {
            Cipher::Aes128Cbc => (cbc_encrypt::<Aes128>(key, &iv, value.as_ref()), Vec::new()),
            Cipher::Aes256Cbc => (cbc_encrypt::<Aes256>(key, &iv, value.as_ref()), Vec::new()),
            Cipher::Aes128Gcm => gcm_encrypt::<Aes128Gcm>(key, &iv, value.as_ref())?,
            Cipher::Aes256Gcm => gcm_encrypt::<Aes256Gcm>(key, &iv, value.as_ref())?,
        };

        let iv = BASE64.encode(&iv);
        let value = BASE64.encode(&ciphertext);
        let mac = if cipher.is_aead() {
            String::new()
        } else {
            mac(key, &iv, &value)
        };

        // json_encode(['iv', 'value', 'mac', 'tag'], JSON_UNESCAPED_SLASHES). Base64 and hex need
        // no escaping, so serde_json writes the same bytes...
        let json = serde_json::to_vec(&Envelope {
            iv: &iv,
            value: &value,
            mac: &mac,
            tag: &BASE64.encode(&tag),
        })
        .expect("an envelope of strings serializes");

        Ok(BASE64.encode(json))
    }

    /// `Crypt::encrypt()`: PHP-serializes the value, then encrypts it.
    pub fn encrypt(&self, value: &PhpValue) -> Result<String, EncryptError> {
        self.encrypt_string(php_serde::serialize(value))
    }

    /// `Crypt::decryptString()`: returns the decrypted bytes, trying the current key, then each
    /// previous key.
    pub fn decrypt_string(&self, payload: &str) -> Result<Vec<u8>, DecryptError> {
        let cipher = self.key.cipher();
        let envelope = Payload::decode(payload, cipher)?;

        match cipher {
            Cipher::Aes128Cbc => self.cbc_decrypt::<Aes128>(&envelope),
            Cipher::Aes256Cbc => self.cbc_decrypt::<Aes256>(&envelope),
            Cipher::Aes128Gcm => self.gcm_decrypt::<Aes128Gcm>(&envelope),
            Cipher::Aes256Gcm => self.gcm_decrypt::<Aes256Gcm>(&envelope),
        }
    }

    /// `Crypt::decrypt()`: decrypts, then unserializes with [`php_serde::Limits::default`].
    pub fn decrypt(&self, payload: &str) -> Result<PhpValue, DecryptError> {
        Ok(php_serde::unserialize(&self.decrypt_string(payload)?)?)
    }

    fn cbc_decrypt<C>(&self, envelope: &Payload) -> Result<Vec<u8>, DecryptError>
    where
        C: BlockCipherDecrypt,
        cbc::Decryptor<C>: KeyIvInit + BlockModeDecrypt,
    {
        // ensureTagIsValid(): a tag on a non-AEAD cipher is rejected...
        if envelope.tag.is_some() {
            return Err(DecryptError::Failed);
        }

        // Like Encrypter::decrypt(), check every key and keep the first that matches...
        let mut valid_key = None;
        for key in self.key.all() {
            let expected = mac(key, &envelope.iv, &envelope.value);
            let matches = bool::from(expected.as_bytes().ct_eq(envelope.mac.as_bytes()));

            if matches && valid_key.is_none() {
                valid_key = Some(key);
            }
        }
        let key = valid_key.ok_or(DecryptError::InvalidMac)?;

        let ciphertext = BASE64
            .decode(&envelope.value)
            .map_err(|_| DecryptError::Failed)?;

        cbc::Decryptor::<C>::new_from_slices(key, &envelope.iv_bytes)
            .map_err(|_| DecryptError::Failed)?
            .decrypt_padded_vec::<Pkcs7>(&ciphertext)
            .map_err(|_| DecryptError::Failed)
    }

    fn gcm_decrypt<C: KeyInit + AeadInOut>(
        &self,
        envelope: &Payload,
    ) -> Result<Vec<u8>, DecryptError> {
        let tag = envelope.tag.as_deref().unwrap_or_default();
        if tag.len() != GCM_TAG_SIZE {
            return Err(DecryptError::Failed);
        }

        let ciphertext = BASE64
            .decode(&envelope.value)
            .map_err(|_| DecryptError::Failed)?;
        let nonce =
            Nonce::<C>::try_from(envelope.iv_bytes.as_slice()).map_err(|_| DecryptError::Failed)?;
        let tag = Tag::<C>::try_from(tag).map_err(|_| DecryptError::Failed)?;

        self.key
            .all()
            .find_map(|key| {
                let cipher = C::new_from_slice(key).ok()?;
                let mut buffer = ciphertext.clone();
                cipher
                    .decrypt_inout_detached(&nonce, b"", buffer.as_mut_slice().into(), &tag)
                    .ok()?;

                Some(buffer)
            })
            .ok_or(DecryptError::Failed)
    }
}

#[derive(Serialize)]
struct Envelope<'a> {
    iv: &'a str,
    value: &'a str,
    mac: &'a str,
    tag: &'a str,
}

/// A payload that passed `Encrypter::getJsonPayload()` and `validPayload()`.
struct Payload {
    iv: String,
    iv_bytes: Vec<u8>,
    value: String,
    mac: String,
    /// `None` when PHP's `empty($payload['tag'])` is true.
    tag: Option<Vec<u8>>,
}

impl Payload {
    fn decode(payload: &str, cipher: Cipher) -> Result<Self, DecryptError> {
        let json = BASE64
            .decode(payload)
            .map_err(|_| DecryptError::InvalidPayload)?;
        let Ok(Value::Object(mut fields)) = serde_json::from_slice(&json) else {
            return Err(DecryptError::InvalidPayload);
        };

        let mut required = |name: &str| match fields.shift_remove(name) {
            Some(Value::String(value)) => Ok(value),
            _ => Err(DecryptError::InvalidPayload),
        };
        let (iv, value, mac) = (required("iv")?, required("value")?, required("mac")?);

        // isset($payload['tag']) && ! is_string($payload['tag']) is invalid; null counts as unset...
        let tag = match fields.shift_remove("tag") {
            None | Some(Value::Null) => None,
            Some(Value::String(tag)) if tag.is_empty() || tag == "0" => None,
            Some(Value::String(tag)) => Some(BASE64.decode(tag).map_err(|_| DecryptError::Failed)?),
            Some(_) => return Err(DecryptError::InvalidPayload),
        };

        let iv_bytes = BASE64
            .decode(&iv)
            .map_err(|_| DecryptError::InvalidPayload)?;
        if iv_bytes.len() != cipher.iv_size() {
            return Err(DecryptError::InvalidPayload);
        }

        Ok(Self {
            iv,
            iv_bytes,
            value,
            mac,
            tag,
        })
    }
}

/// `Encrypter::hash()`: `hash_hmac('sha256', $iv.$value, $key)` over the base64 strings.
fn mac(key: &[u8], iv: &str, value: &str) -> String {
    let mut mac = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(key)
        .expect("HMAC accepts keys of any length");
    mac.update(iv.as_bytes());
    mac.update(value.as_bytes());

    hex::encode(mac.finalize().into_bytes())
}

fn cbc_encrypt<C>(key: &[u8], iv: &[u8], plaintext: &[u8]) -> Vec<u8>
where
    C: BlockCipherEncrypt,
    cbc::Encryptor<C>: KeyIvInit + BlockModeEncrypt,
{
    cbc::Encryptor::<C>::new_from_slices(key, iv)
        .expect("the key and IV sizes come from the cipher")
        .encrypt_padded_vec::<Pkcs7>(plaintext)
}

fn gcm_encrypt<C: KeyInit + AeadInOut>(
    key: &[u8],
    iv: &[u8],
    plaintext: &[u8],
) -> Result<(Vec<u8>, Vec<u8>), EncryptError> {
    let cipher = C::new_from_slice(key).expect("the key size comes from the cipher");
    let nonce = Nonce::<C>::try_from(iv).expect("the IV size comes from the cipher");

    let mut buffer = plaintext.to_vec();
    let tag = cipher
        .encrypt_inout_detached(&nonce, b"", buffer.as_mut_slice().into())
        .map_err(|_| EncryptError::TooLarge)?;

    Ok((buffer, tag.to_vec()))
}

/// The key, cipher, or previous keys are invalid. Messages never include key material.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum KeyError {
    #[error("no application encryption key has been specified (APP_KEY)")]
    Missing,
    #[error("the encryption key is empty")]
    Empty,
    #[error("the encryption key after \"base64:\" isn't valid base64")]
    InvalidBase64,
    #[error("the encryption key is {length} bytes, but {cipher} needs {}", .cipher.key_size())]
    InvalidLength { cipher: Cipher, length: usize },
    #[error("key {position} of APP_PREVIOUS_KEYS isn't a valid key for the cipher")]
    InvalidPreviousKey { position: usize },
    #[error(
        "unsupported cipher {0:?}; supported ciphers are aes-128-cbc, aes-256-cbc, aes-128-gcm and aes-256-gcm"
    )]
    UnsupportedCipher(String),
}

/// A value couldn't be encrypted.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EncryptError {
    #[error("the operating system couldn't provide random bytes: {0}")]
    Random(getrandom::Error),
    #[error("the value is too large for AES-GCM")]
    TooLarge,
}

/// A payload couldn't be decrypted. The variants match the messages of PHP's `DecryptException`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DecryptError {
    #[error("the payload is invalid")]
    InvalidPayload,
    #[error("the MAC is invalid")]
    InvalidMac,
    #[error("could not decrypt the data")]
    Failed,
    #[error("the decrypted value couldn't be unserialized: {0}")]
    Unserialize(#[from] php_serde::Error),
}
