//! Message Stream Encryption / Protocol Encryption (MSE/PE).
//!
//! The handshake hides the BitTorrent info hash from passive observers and
//! upgrades the connection to RC4. RC4 is weak by modern standards; this is
//! obfuscation against DPI and throttling, not strong confidentiality. See
//! `docs/torrent-peer-encryption-design.md`.

use std::io;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::LazyLock;
use std::time::Duration;

use num_bigint::BigUint;
use rand::{Rng, RngCore};
use rc4::{consts::U20, KeyInit, Rc4, StreamCipher};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::{Result, TorrentError};

const PRIME_HEX: &str = "ffffffffffffffffc90fdaa22168c234c4c6628b80dc1cd129024e088a67cc74020bbea63b139b22514a08798e3404ddef9519b3cd3a431b302b0a6df25f14374fe1356d6d51c245e485b576625e7ec6f44c42e9a63a36210000000000090563";
static PRIME: LazyLock<BigUint> =
    LazyLock::new(|| BigUint::parse_bytes(PRIME_HEX.as_bytes(), 16).expect("valid MSE prime"));
const RC4_DISCARD: usize = 1024;
const MAX_PAD: usize = 512;
const CRYPTO_RC4: u32 = 0x02;
const MSE_TIMEOUT: Duration = Duration::from_secs(10);

type Rc4State = Rc4<U20>;

/// Peer encryption policy. The library default is `Off`; daemon and desktop
/// startup set `Prefer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MseMode {
    Off,
    Prefer,
    Require,
}

impl MseMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Prefer => "prefer",
            Self::Require => "require",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "disable" | "disabled" => Some(Self::Off),
            "prefer" | "preferred" => Some(Self::Prefer),
            "require" | "required" => Some(Self::Require),
            _ => None,
        }
    }
}

static MODE: AtomicU8 = AtomicU8::new(0);

pub fn set_mode(mode: MseMode) {
    MODE.store(
        match mode {
            MseMode::Off => 0,
            MseMode::Prefer => 1,
            MseMode::Require => 2,
        },
        Ordering::Relaxed,
    );
}

pub fn mode() -> MseMode {
    match MODE.load(Ordering::Relaxed) {
        1 => MseMode::Prefer,
        2 => MseMode::Require,
        _ => MseMode::Off,
    }
}

/// A stream after the MSE handshake. This implementation offers RC4 only, so
/// both directions are always encrypted.
pub struct MseStream<S> {
    inner: S,
    read_cipher: Rc4State,
    write_cipher: Rc4State,
    /// Decrypted initial application data from the peer (IA).
    prefix: Vec<u8>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> MseStream<S> {
    pub async fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.prefix.is_empty() {
            let n = buf.len().min(self.prefix.len());
            buf[..n].copy_from_slice(&self.prefix[..n]);
            self.prefix.drain(..n);
            return Ok(n);
        }
        let n = self.inner.read(buf).await?;
        self.read_cipher.apply_keystream(&mut buf[..n]);
        Ok(n)
    }

    pub async fn read_exact(&mut self, mut buf: &mut [u8]) -> io::Result<()> {
        while !buf.is_empty() {
            let n = self.read(buf).await?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "MSE stream closed early",
                ));
            }
            buf = &mut buf[n..];
        }
        Ok(())
    }

    pub async fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        let mut encrypted = data.to_vec();
        self.write_cipher.apply_keystream(&mut encrypted);
        self.inner.write_all(&encrypted).await
    }

    pub fn is_encrypted(&self) -> bool {
        true
    }
}

fn protocol(message: &str) -> TorrentError {
    TorrentError::PeerWireError(format!("MSE: {message}"))
}

fn io_error(error: io::Error) -> TorrentError {
    TorrentError::Io(error.to_string())
}

fn hash(parts: &[&[u8]]) -> [u8; 20] {
    let mut hasher = Sha1::new();
    for part in parts {
        hasher.update(part);
    }
    let digest = hasher.finalize();
    let mut out = [0u8; 20];
    out.copy_from_slice(&digest);
    out
}

fn private_key() -> BigUint {
    let upper = &*PRIME - BigUint::from(1u8);
    loop {
        let mut bytes = [0u8; 20];
        rand::thread_rng().fill_bytes(&mut bytes);
        let value = BigUint::from_bytes_be(&bytes);
        if value > BigUint::from(1u8) && value < upper {
            return value;
        }
    }
}

fn encode96(value: &BigUint) -> Result<[u8; 96]> {
    let bytes = value.to_bytes_be();
    if bytes.len() > 96 {
        return Err(protocol("Diffie-Hellman value exceeds 96 bytes"));
    }
    let mut out = [0u8; 96];
    out[96 - bytes.len()..].copy_from_slice(&bytes);
    Ok(out)
}

fn public_key(private: &BigUint) -> Result<[u8; 96]> {
    encode96(&BigUint::from(2u8).modpow(private, &PRIME))
}

fn shared_secret(peer: &[u8; 96], private: &BigUint) -> Result<[u8; 96]> {
    let peer = BigUint::from_bytes_be(peer);
    let upper = &*PRIME - BigUint::from(1u8);
    if peer <= BigUint::from(1u8) || peer >= upper {
        return Err(protocol("invalid Diffie-Hellman public key"));
    }
    encode96(&peer.modpow(private, &PRIME))
}

fn rc4(key: &[u8; 20]) -> Rc4State {
    let mut state = Rc4::<U20>::new_from_slice(key).expect("20-byte RC4 key");
    let mut discard = [0u8; RC4_DISCARD];
    state.apply_keystream(&mut discard);
    state
}

async fn write_all_timed<S: AsyncWrite + Unpin>(stream: &mut S, data: &[u8]) -> Result<()> {
    tokio::time::timeout(MSE_TIMEOUT, stream.write_all(data))
        .await
        .map_err(|_| protocol("write timed out"))?
        .map_err(io_error)
}

async fn read_exact_timed<S: AsyncRead + Unpin>(stream: &mut S, buf: &mut [u8]) -> Result<()> {
    tokio::time::timeout(MSE_TIMEOUT, stream.read_exact(buf))
        .await
        .map_err(|_| protocol("read timed out"))?
        .map_err(io_error)?;
    Ok(())
}

async fn read_decrypt<S: AsyncRead + Unpin>(
    stream: &mut S,
    cipher: &mut Rc4State,
    buf: &mut [u8],
) -> Result<()> {
    read_exact_timed(stream, buf).await?;
    cipher.apply_keystream(buf);
    Ok(())
}

fn random_bytes(len: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; len];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes
}

/// Client side of the MSE handshake. The caller must send the BitTorrent
/// handshake through the returned stream next.
pub async fn initiate<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    info_hash: [u8; 20],
) -> Result<MseStream<S>> {
    tokio::time::timeout(MSE_TIMEOUT, initiate_inner(stream, info_hash))
        .await
        .map_err(|_| protocol("handshake timed out"))?
}

async fn initiate_inner<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    info_hash: [u8; 20],
) -> Result<MseStream<S>> {
    let private = private_key();
    let public = public_key(&private)?;
    let pad = rand::thread_rng().gen_range(0..=MAX_PAD);
    let mut packet = Vec::with_capacity(96 + pad);
    packet.extend_from_slice(&public);
    packet.extend_from_slice(&random_bytes(pad));
    write_all_timed(&mut stream, &packet).await?;

    let mut peer_public = [0u8; 96];
    read_exact_timed(&mut stream, &mut peer_public).await?;
    let secret = shared_secret(&peer_public, &private)?;

    let req1 = hash(&[b"req1", &secret]);
    let req2 = hash(&[b"req2", &info_hash]);
    let req3 = hash(&[b"req3", &secret]);
    let mut obfuscated = [0u8; 20];
    for index in 0..20 {
        obfuscated[index] = req2[index] ^ req3[index];
    }

    let key_a = hash(&[b"keyA", &secret, &info_hash]);
    let key_b = hash(&[b"keyB", &secret, &info_hash]);
    let mut outgoing = rc4(&key_a);
    let mut incoming = rc4(&key_b);

    let mut request = Vec::with_capacity(40 + 14);
    request.extend_from_slice(&req1);
    request.extend_from_slice(&obfuscated);
    let mut control = Vec::with_capacity(14);
    control.extend_from_slice(&[0u8; 8]);
    control.extend_from_slice(&CRYPTO_RC4.to_be_bytes());
    control.extend_from_slice(&0u16.to_be_bytes());
    control.extend_from_slice(&0u16.to_be_bytes());
    outgoing.apply_keystream(&mut control);
    request.extend_from_slice(&control);
    write_all_timed(&mut stream, &request).await?;

    // PadB is random and its length is unknown. Find the encrypted VC marker,
    // then consume the VC keystream and decrypt the server's selection.
    let mut marker_cipher = rc4(&key_b);
    let mut marker = [0u8; 8];
    marker_cipher.apply_keystream(&mut marker);
    let mut window = [0u8; 8];
    let mut found = false;
    for _ in 0..(MAX_PAD + 8) {
        let mut byte = [0u8; 1];
        read_exact_timed(&mut stream, &mut byte).await?;
        window.rotate_left(1);
        window[7] = byte[0];
        if window == marker {
            found = true;
            break;
        }
    }
    if !found {
        return Err(protocol("verification constant not found"));
    }
    let mut vc = [0u8; 8];
    incoming.apply_keystream(&mut vc);

    let mut select = [0u8; 4];
    read_decrypt(&mut stream, &mut incoming, &mut select).await?;
    if u32::from_be_bytes(select) != CRYPTO_RC4 {
        return Err(protocol("peer did not select RC4"));
    }
    let mut pad_len = [0u8; 2];
    read_decrypt(&mut stream, &mut incoming, &mut pad_len).await?;
    let pad_len = u16::from_be_bytes(pad_len) as usize;
    if pad_len > MAX_PAD {
        return Err(protocol("peer padding is too large"));
    }
    let mut pad = vec![0u8; pad_len];
    if pad_len > 0 {
        read_decrypt(&mut stream, &mut incoming, &mut pad).await?;
    }

    Ok(MseStream {
        inner: stream,
        read_cipher: incoming,
        write_cipher: outgoing,
        prefix: Vec::new(),
    })
}

/// Server side of the MSE handshake. `known` must contain the info hashes the
/// caller is willing to serve. Returns the matched info hash and the stream.
pub async fn accept<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    known: &[[u8; 20]],
) -> Result<([u8; 20], MseStream<S>)> {
    tokio::time::timeout(MSE_TIMEOUT, accept_inner(stream, known))
        .await
        .map_err(|_| protocol("handshake timed out"))?
}

async fn accept_inner<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    known: &[[u8; 20]],
) -> Result<([u8; 20], MseStream<S>)> {
    let private = private_key();
    let public = public_key(&private)?;
    let pad = rand::thread_rng().gen_range(0..=MAX_PAD);
    let mut packet = Vec::with_capacity(96 + pad);
    packet.extend_from_slice(&public);
    packet.extend_from_slice(&random_bytes(pad));

    // The initiator sends Ya first; only then does the receiver answer. This
    // keeps the order spec-faithful and avoids answering a port scanner.
    let mut peer_public = [0u8; 96];
    read_exact_timed(&mut stream, &mut peer_public).await?;
    let secret = shared_secret(&peer_public, &private)?;
    write_all_timed(&mut stream, &packet).await?;
    let req1 = hash(&[b"req1", &secret]);
    let req3 = hash(&[b"req3", &secret]);

    // PadA is random and its length is unknown. Scan plaintext for req1.
    let mut window = [0u8; 20];
    let mut found = false;
    for _ in 0..(MAX_PAD + 20) {
        let mut byte = [0u8; 1];
        read_exact_timed(&mut stream, &mut byte).await?;
        window.rotate_left(1);
        window[19] = byte[0];
        if window == req1 {
            found = true;
            break;
        }
    }
    if !found {
        return Err(protocol("request hash not found"));
    }

    let mut obfuscated = [0u8; 20];
    read_exact_timed(&mut stream, &mut obfuscated).await?;
    let mut req2 = [0u8; 20];
    for index in 0..20 {
        req2[index] = obfuscated[index] ^ req3[index];
    }
    let mut matched = None;
    for info_hash in known {
        if hash(&[b"req2", info_hash]) == req2 {
            matched = Some(*info_hash);
            break;
        }
    }
    let info_hash = matched.ok_or_else(|| protocol("unknown info hash"))?;

    let key_a = hash(&[b"keyA", &secret, &info_hash]);
    let key_b = hash(&[b"keyB", &secret, &info_hash]);
    let mut incoming = rc4(&key_a);
    let mut outgoing = rc4(&key_b);

    let mut vc = [0u8; 8];
    read_decrypt(&mut stream, &mut incoming, &mut vc).await?;
    if vc != [0u8; 8] {
        return Err(protocol("verification constant mismatch"));
    }
    let mut provide = [0u8; 4];
    read_decrypt(&mut stream, &mut incoming, &mut provide).await?;
    if u32::from_be_bytes(provide) & CRYPTO_RC4 == 0 {
        return Err(protocol("peer did not offer RC4"));
    }
    let mut pad_len = [0u8; 2];
    read_decrypt(&mut stream, &mut incoming, &mut pad_len).await?;
    let pad_len = u16::from_be_bytes(pad_len) as usize;
    if pad_len > MAX_PAD {
        return Err(protocol("peer padding is too large"));
    }
    let mut pad = vec![0u8; pad_len];
    if pad_len > 0 {
        read_decrypt(&mut stream, &mut incoming, &mut pad).await?;
    }
    let mut ia_len = [0u8; 2];
    read_decrypt(&mut stream, &mut incoming, &mut ia_len).await?;
    let ia_len = u16::from_be_bytes(ia_len) as usize;
    let mut ia = vec![0u8; ia_len];
    if ia_len > 0 {
        read_decrypt(&mut stream, &mut incoming, &mut ia).await?;
    }

    let mut response = Vec::with_capacity(14);
    response.extend_from_slice(&[0u8; 8]);
    response.extend_from_slice(&CRYPTO_RC4.to_be_bytes());
    response.extend_from_slice(&0u16.to_be_bytes());
    outgoing.apply_keystream(&mut response);
    write_all_timed(&mut stream, &response).await?;

    Ok((
        info_hash,
        MseStream {
            inner: stream,
            read_cipher: incoming,
            write_cipher: outgoing,
            prefix: ia,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[test]
    fn diffie_hellman_agrees() {
        let a = private_key();
        let b = private_key();
        let ya = public_key(&a).unwrap();
        let yb = public_key(&b).unwrap();
        assert_eq!(
            shared_secret(&yb, &a).unwrap(),
            shared_secret(&ya, &b).unwrap()
        );
    }

    #[test]
    fn rc4_discards_the_first_kilobyte_of_keystream() {
        let key = [7u8; 20];
        let mut raw = Rc4::<U20>::new_from_slice(&key).unwrap();
        let mut full = vec![0u8; RC4_DISCARD + 64];
        raw.apply_keystream(&mut full);

        let mut after_discard = rc4(&key);
        let mut got = [0u8; 64];
        after_discard.apply_keystream(&mut got);
        assert_eq!(&got, &full[RC4_DISCARD..]);
        assert_ne!(&got, &full[..64], "the weak RC4 prefix must be skipped");
    }

    #[tokio::test]
    async fn handshake_round_trips_encrypted_payload() {
        let info_hash = [0x42u8; 20];
        let (client_io, server_io) = duplex(8192);
        let server = tokio::spawn(async move {
            let (matched, mut stream) = accept(server_io, &[info_hash]).await.unwrap();
            assert_eq!(matched, info_hash);
            let mut received = [0u8; 5];
            stream.read_exact(&mut received).await.unwrap();
            assert_eq!(&received, b"hello");
            stream.write_all(b"world").await.unwrap();
        });

        let mut client = initiate(client_io, info_hash).await.unwrap();
        assert!(client.is_encrypted());
        client.write_all(b"hello").await.unwrap();
        let mut received = [0u8; 5];
        client.read_exact(&mut received).await.unwrap();
        assert_eq!(&received, b"world");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn unknown_info_hash_is_rejected() {
        let (client_io, server_io) = duplex(8192);
        let server = tokio::spawn(async move {
            let result = accept(server_io, &[[0x11u8; 20]]).await;
            assert!(
                result.is_err(),
                "the server must not accept an unknown hash"
            );
        });
        let client = tokio::spawn(async move {
            let _ = initiate(client_io, [0x22u8; 20]).await;
        });
        server.await.unwrap();
        client.abort();
    }
}
