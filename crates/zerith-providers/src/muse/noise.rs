//! `Noise_XX_25519_AESGCM_SHA256`, the suite the muse.ai web client speaks to
//! its Hatch VM (exact string from the hatch-web bundle, as recorded by
//! manishkumar1601/muse-ai-api, MIT; the state machine follows its
//! `src/noise/{symmetric,cipher,handshake}.ts` and the Noise spec rev 34).
//!
//! Built on what the tree already has: `ring` for AES-256-GCM, SHA-256 and
//! HMAC. `ring` only offers single-use X25519 keys and XX uses the ephemeral
//! twice (`ee`, `es`), so X25519 comes from `ed25519-compact` (MIT, no
//! dependencies). `snow` was not used: every resolver it ships pulls in
//! `curve25519-dalek` (BSD-3-Clause).
//!
//! Both roles are implemented: the initiator talks to Hatch, the responder
//! lets the tests run a real handshake in process.

use ed25519_compact::x25519;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::digest::{digest, SHA256};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};

pub const PROTOCOL_NAME: &str = "Noise_XX_25519_AESGCM_SHA256";
const HASHLEN: usize = 32;
const DHLEN: usize = 32;
const TAGLEN: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoiseError {
    /// Authentication failed: wrong key, tampered bytes or a nonce out of
    /// step. Fatal for the connection: the nonces can no longer agree.
    Decrypt,
    Short(&'static str),
    Dh,
    Order(&'static str),
    NonceExhausted,
}

impl std::fmt::Display for NoiseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoiseError::Decrypt => write!(f, "noise: falha de autenticação (AES-GCM)"),
            NoiseError::Short(what) => write!(f, "noise: {what} curta demais"),
            NoiseError::Dh => write!(f, "noise: chave pública inválida (X25519)"),
            NoiseError::Order(what) => write!(f, "noise: {what} fora de ordem"),
            NoiseError::NonceExhausted => write!(f, "noise: nonce esgotado"),
        }
    }
}

type NResult<T> = std::result::Result<T, NoiseError>;

fn sha256(parts: &[&[u8]]) -> [u8; HASHLEN] {
    let mut buf = Vec::with_capacity(parts.iter().map(|p| p.len()).sum());
    for p in parts {
        buf.extend_from_slice(p);
    }
    let d = digest(&SHA256, &buf);
    let mut out = [0u8; HASHLEN];
    out.copy_from_slice(d.as_ref());
    out
}

fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; HASHLEN] {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    let mut ctx = hmac::Context::with_key(&k);
    for p in parts {
        ctx.update(p);
    }
    let tag = ctx.sign();
    let mut out = [0u8; HASHLEN];
    out.copy_from_slice(tag.as_ref());
    out
}

/// Noise `HKDF(ck, ikm)` with two outputs.
fn hkdf2(ck: &[u8; HASHLEN], ikm: &[u8]) -> ([u8; HASHLEN], [u8; HASHLEN]) {
    let temp = hmac_sha256(ck, &[ikm]);
    let o1 = hmac_sha256(&temp, &[&[1u8]]);
    let o2 = hmac_sha256(&temp, &[&o1, &[2u8]]);
    (o1, o2)
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    SystemRandom::new()
        .fill(&mut b)
        .expect("SystemRandom não falha nas plataformas suportadas");
    b
}

/// An X25519 key pair. The secret is wiped on drop by the crate.
pub struct KeyPair {
    secret: x25519::SecretKey,
    pub public: [u8; DHLEN],
}

impl KeyPair {
    pub fn generate() -> Self {
        Self::from_secret(random::<32>())
    }

    pub fn from_secret(bytes: [u8; 32]) -> Self {
        let secret = x25519::SecretKey::new(bytes);
        let public = *secret
            .recover_public_key()
            .expect("um segredo X25519 sempre tem chave pública");
        Self { secret, public }
    }

    fn dh(&self, remote: &[u8]) -> NResult<[u8; DHLEN]> {
        let pk = x25519::PublicKey::from_slice(remote).map_err(|_| NoiseError::Dh)?;
        // the crate refuses an all-zero result (low-order point): good, Noise
        // would otherwise mix a known constant into the key
        let out = pk.dh(&self.secret).map_err(|_| NoiseError::Dh)?;
        Ok(*out)
    }
}

/// One direction of the transport: AES-256-GCM with the Noise nonce
/// (4 zero bytes + 8-byte big-endian counter).
pub struct CipherState {
    key: LessSafeKey,
    n: u64,
}

impl CipherState {
    fn new(k: &[u8; 32]) -> Self {
        let unbound = UnboundKey::new(&AES_256_GCM, k).expect("chave AES-256 de 32 bytes");
        Self {
            key: LessSafeKey::new(unbound),
            n: 0,
        }
    }

    fn nonce(&mut self) -> NResult<Nonce> {
        if self.n == u64::MAX {
            return Err(NoiseError::NonceExhausted);
        }
        let mut iv = [0u8; 12];
        iv[4..].copy_from_slice(&self.n.to_be_bytes());
        self.n += 1;
        Ok(Nonce::assume_unique_for_key(iv))
    }

    pub fn encrypt(&mut self, ad: &[u8], plaintext: &[u8]) -> NResult<Vec<u8>> {
        let nonce = self.nonce()?;
        let mut buf = plaintext.to_vec();
        self.key
            .seal_in_place_append_tag(nonce, Aad::from(ad), &mut buf)
            .map_err(|_| NoiseError::Decrypt)?;
        Ok(buf)
    }

    pub fn decrypt(&mut self, ad: &[u8], ciphertext: &[u8]) -> NResult<Vec<u8>> {
        if ciphertext.len() < TAGLEN {
            return Err(NoiseError::Short("mensagem cifrada"));
        }
        let nonce = self.nonce()?;
        let mut buf = ciphertext.to_vec();
        let plain = self
            .key
            .open_in_place(nonce, Aad::from(ad), &mut buf)
            .map_err(|_| NoiseError::Decrypt)?;
        let len = plain.len();
        buf.truncate(len);
        Ok(buf)
    }

    pub fn nonce_value(&self) -> u64 {
        self.n
    }
}

struct SymmetricState {
    h: [u8; HASHLEN],
    ck: [u8; HASHLEN],
    k: Option<CipherState>,
}

impl SymmetricState {
    fn new() -> Self {
        let name = PROTOCOL_NAME.as_bytes();
        let h = if name.len() <= HASHLEN {
            let mut h = [0u8; HASHLEN];
            h[..name.len()].copy_from_slice(name);
            h
        } else {
            sha256(&[name])
        };
        Self { h, ck: h, k: None }
    }

    fn mix_hash(&mut self, data: &[u8]) {
        self.h = sha256(&[&self.h, data]);
    }

    fn mix_key(&mut self, ikm: &[u8]) {
        let (ck, k) = hkdf2(&self.ck, ikm);
        self.ck = ck;
        self.k = Some(CipherState::new(&k));
    }

    fn encrypt_and_hash(&mut self, pt: &[u8]) -> NResult<Vec<u8>> {
        let h = self.h;
        let ct = match &mut self.k {
            Some(k) => k.encrypt(&h, pt)?,
            None => pt.to_vec(),
        };
        self.mix_hash(&ct);
        Ok(ct)
    }

    fn decrypt_and_hash(&mut self, ct: &[u8]) -> NResult<Vec<u8>> {
        let h = self.h;
        let pt = match &mut self.k {
            Some(k) => k.decrypt(&h, ct)?,
            None => ct.to_vec(),
        };
        self.mix_hash(ct);
        Ok(pt)
    }

    fn split(&self) -> (CipherState, CipherState) {
        let (k1, k2) = hkdf2(&self.ck, &[]);
        (CipherState::new(&k1), CipherState::new(&k2))
    }
}

/// The two transport directions after a completed handshake.
pub struct Transport {
    pub send: CipherState,
    pub recv: CipherState,
    pub handshake_hash: [u8; HASHLEN],
    pub remote_static: [u8; DHLEN],
}

/// The XX handshake for either side. Messages must be written/read in
/// pattern order; anything else is an `Order` error instead of a silent
/// desync.
pub struct Handshake {
    ss: SymmetricState,
    s: KeyPair,
    e: Option<KeyPair>,
    re: Option<[u8; DHLEN]>,
    rs: Option<[u8; DHLEN]>,
    initiator: bool,
    step: u8,
}

fn key32(b: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 32];
    k.copy_from_slice(&b[..32]);
    k
}

impl Handshake {
    pub fn initiator(s: KeyPair) -> Self {
        Self::new(s, true)
    }

    pub fn responder(s: KeyPair) -> Self {
        Self::new(s, false)
    }

    fn new(s: KeyPair, initiator: bool) -> Self {
        let mut ss = SymmetricState::new();
        ss.mix_hash(&[]); // empty prologue
        Self {
            ss,
            s,
            e: None,
            re: None,
            rs: None,
            initiator,
            step: 0,
        }
    }

    fn expect(&self, initiator: bool, step: u8, what: &'static str) -> NResult<()> {
        if self.initiator != initiator || self.step != step {
            return Err(NoiseError::Order(what));
        }
        Ok(())
    }

    /// `-> e` (initiator). `e` is normally fresh; tests may pin it.
    pub fn write_msg1(&mut self, payload: &[u8], e: Option<KeyPair>) -> NResult<Vec<u8>> {
        self.expect(true, 0, "mensagem 1")?;
        let e = e.unwrap_or_else(KeyPair::generate);
        self.ss.mix_hash(&e.public);
        let mut out = e.public.to_vec();
        out.extend(self.ss.encrypt_and_hash(payload)?);
        self.e = Some(e);
        self.step = 1;
        Ok(out)
    }

    /// `-> e` (responder side).
    pub fn read_msg1(&mut self, msg: &[u8]) -> NResult<Vec<u8>> {
        self.expect(false, 0, "mensagem 1")?;
        if msg.len() < DHLEN {
            return Err(NoiseError::Short("mensagem 1"));
        }
        let re = key32(msg);
        self.ss.mix_hash(&re);
        self.re = Some(re);
        let payload = self.ss.decrypt_and_hash(&msg[DHLEN..])?;
        self.step = 1;
        Ok(payload)
    }

    /// `<- e, ee, s, es` (responder side).
    pub fn write_msg2(&mut self, payload: &[u8], e: Option<KeyPair>) -> NResult<Vec<u8>> {
        self.expect(false, 1, "mensagem 2")?;
        let re = self.re.ok_or(NoiseError::Order("mensagem 2"))?;
        let e = e.unwrap_or_else(KeyPair::generate);
        self.ss.mix_hash(&e.public);
        let mut out = e.public.to_vec();
        self.ss.mix_key(&e.dh(&re)?); // ee
        let s_pub = self.s.public;
        out.extend(self.ss.encrypt_and_hash(&s_pub)?);
        self.ss.mix_key(&self.s.dh(&re)?); // es
        out.extend(self.ss.encrypt_and_hash(payload)?);
        self.e = Some(e);
        self.step = 2;
        Ok(out)
    }

    /// `<- e, ee, s, es` (initiator side). The payload is the server's
    /// attestation bundle; returned for callers that want to look at it.
    pub fn read_msg2(&mut self, msg: &[u8]) -> NResult<Vec<u8>> {
        self.expect(true, 1, "mensagem 2")?;
        if msg.len() < DHLEN + DHLEN + TAGLEN + TAGLEN {
            return Err(NoiseError::Short("mensagem 2"));
        }
        let e = self.e.as_ref().ok_or(NoiseError::Order("mensagem 2"))?;
        let re = key32(msg);
        self.ss.mix_hash(&re);
        let ee = e.dh(&re)?;
        self.ss.mix_key(&ee);
        let rs_bytes = self
            .ss
            .decrypt_and_hash(&msg[DHLEN..DHLEN + DHLEN + TAGLEN])?;
        let rs = key32(&rs_bytes);
        let es = e.dh(&rs)?;
        self.ss.mix_key(&es);
        let payload = self.ss.decrypt_and_hash(&msg[DHLEN + DHLEN + TAGLEN..])?;
        self.re = Some(re);
        self.rs = Some(rs);
        self.step = 2;
        Ok(payload)
    }

    /// `-> s, se` (initiator). Ends the handshake: returns the message and
    /// the transport, `send` first.
    pub fn write_msg3(mut self, payload: &[u8]) -> NResult<(Vec<u8>, Transport)> {
        self.expect(true, 2, "mensagem 3")?;
        let re = self.re.ok_or(NoiseError::Order("mensagem 3"))?;
        let rs = self.rs.ok_or(NoiseError::Order("mensagem 3"))?;
        let s_pub = self.s.public;
        let mut out = self.ss.encrypt_and_hash(&s_pub)?;
        self.ss.mix_key(&self.s.dh(&re)?); // se
        out.extend(self.ss.encrypt_and_hash(payload)?);
        let (c1, c2) = self.ss.split();
        Ok((
            out,
            Transport {
                send: c1,
                recv: c2,
                handshake_hash: self.ss.h,
                remote_static: rs,
            },
        ))
    }

    /// `-> s, se` (responder side). Returns the payload and the transport.
    pub fn read_msg3(mut self, msg: &[u8]) -> NResult<(Vec<u8>, Transport)> {
        self.expect(false, 2, "mensagem 3")?;
        if msg.len() < DHLEN + TAGLEN + TAGLEN {
            return Err(NoiseError::Short("mensagem 3"));
        }
        let e = self.e.as_ref().ok_or(NoiseError::Order("mensagem 3"))?;
        let rs_bytes = self.ss.decrypt_and_hash(&msg[..DHLEN + TAGLEN])?;
        let rs = key32(&rs_bytes);
        let se = e.dh(&rs)?;
        self.ss.mix_key(&se);
        let payload = self.ss.decrypt_and_hash(&msg[DHLEN + TAGLEN..])?;
        let (c1, c2) = self.ss.split();
        Ok((
            payload,
            Transport {
                send: c2,
                recv: c1,
                handshake_hash: self.ss.h,
                remote_static: rs,
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// RFC 7748 §6.1: the X25519 crate gives the published shared secret.
    #[test]
    fn x25519_matches_rfc7748() {
        let alice = KeyPair::from_secret(key32(&hex(
            "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a",
        )));
        let bob = KeyPair::from_secret(key32(&hex(
            "5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb",
        )));
        assert_eq!(
            alice.public.to_vec(),
            hex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a")
        );
        assert_eq!(
            bob.public.to_vec(),
            hex("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f")
        );
        let shared = hex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
        assert_eq!(alice.dh(&bob.public).unwrap().to_vec(), shared);
        assert_eq!(bob.dh(&alice.public).unwrap().to_vec(), shared);
        // a low-order point is refused instead of mixing zeros into the key
        assert_eq!(alice.dh(&[0u8; 32]), Err(NoiseError::Dh));
    }

    #[test]
    fn the_initial_hash_is_the_padded_protocol_name() {
        let ss = SymmetricState::new();
        assert_eq!(&ss.h[..PROTOCOL_NAME.len()], PROTOCOL_NAME.as_bytes());
        assert!(ss.h[PROTOCOL_NAME.len()..].iter().all(|b| *b == 0));
    }

    #[test]
    fn nonce_is_four_zero_bytes_and_a_big_endian_counter() {
        // the 3rd message under one key uses counter 2: compare with a
        // hand-built ring seal at iv = 00000000 0000000000000002
        let key = [7u8; 32];
        let mut cs = CipherState::new(&key);
        cs.encrypt(b"", b"a").unwrap();
        cs.encrypt(b"", b"b").unwrap();
        let ours = cs.encrypt(b"ad", b"hello").unwrap();
        let mut iv = [0u8; 12];
        iv[11] = 2;
        let k = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).unwrap());
        let mut theirs = b"hello".to_vec();
        k.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(iv),
            Aad::from(b"ad"),
            &mut theirs,
        )
        .unwrap();
        assert_eq!(ours, theirs);
        assert_eq!(cs.nonce_value(), 3);
    }

    /// The full XX exchange against an in-process responder, with the
    /// message sizes Hatch produces (66 / 166 / 64 bytes).
    #[test]
    fn xx_round_trip_against_an_in_process_responder() {
        let client_static = KeyPair::generate();
        let server_static = KeyPair::generate();
        let server_pub = server_static.public;
        let client_pub = client_static.public;
        let mut init = Handshake::initiator(client_static);
        let mut resp = Handshake::responder(server_static);

        let nonce = random::<32>();
        let m1 = init
            .write_msg1(&crate::muse::proto::msg1_payload(&nonce), None)
            .unwrap();
        assert_eq!(m1.len(), 66);
        let p1 = resp.read_msg1(&m1).unwrap();
        assert_eq!(&p1[..2], &[0x0a, 0x20]);
        assert_eq!(&p1[2..], &nonce);

        let attestation = vec![0x5a; 70];
        let m2 = resp.write_msg2(&attestation, None).unwrap();
        assert_eq!(m2.len(), 166);
        assert_eq!(init.read_msg2(&m2).unwrap(), attestation);

        let (m3, mut ct) = init.write_msg3(&[]).unwrap();
        assert_eq!(m3.len(), 64);
        let (p3, mut st) = resp.read_msg3(&m3).unwrap();
        assert!(p3.is_empty());

        assert_eq!(ct.handshake_hash, st.handshake_hash);
        assert_eq!(ct.remote_static, server_pub);
        assert_eq!(st.remote_static, client_pub);

        // the 16-byte "kick" frame (AEAD over nothing), then traffic both ways
        let kick = ct.send.encrypt(&[], &[]).unwrap();
        assert_eq!(kick.len(), 16);
        assert!(st.recv.decrypt(&[], &kick).unwrap().is_empty());
        for i in 0..5u8 {
            let c = ct.send.encrypt(&[], &[i; 100]).unwrap();
            assert_eq!(st.recv.decrypt(&[], &c).unwrap(), vec![i; 100]);
            let s = st.send.encrypt(&[], b"pong").unwrap();
            assert_eq!(ct.recv.decrypt(&[], &s).unwrap(), b"pong");
        }
    }

    #[test]
    fn tampering_and_reordering_fail_closed() {
        let mut init = Handshake::initiator(KeyPair::generate());
        let mut resp = Handshake::responder(KeyPair::generate());
        let m1 = init.write_msg1(b"", None).unwrap();
        resp.read_msg1(&m1).unwrap();
        let mut m2 = resp.write_msg2(b"att", None).unwrap();
        m2[40] ^= 1; // inside the encrypted static key
        assert_eq!(init.read_msg2(&m2).unwrap_err(), NoiseError::Decrypt);

        // a fresh pair: transport frames out of order do not decrypt
        let mut init = Handshake::initiator(KeyPair::generate());
        let mut resp = Handshake::responder(KeyPair::generate());
        resp.read_msg1(&init.write_msg1(b"", None).unwrap())
            .unwrap();
        init.read_msg2(&resp.write_msg2(b"", None).unwrap())
            .unwrap();
        let (m3, mut ct) = init.write_msg3(b"").unwrap();
        let (_, mut st) = resp.read_msg3(&m3).unwrap();
        let a = ct.send.encrypt(&[], b"a").unwrap();
        let b = ct.send.encrypt(&[], b"b").unwrap();
        assert_eq!(st.recv.decrypt(&[], &b).unwrap_err(), NoiseError::Decrypt);
        let _ = a;

        // writing message 2 as the initiator is an order error
        let mut wrong = Handshake::initiator(KeyPair::generate());
        assert!(matches!(
            wrong.write_msg2(b"", None),
            Err(NoiseError::Order(_))
        ));
        assert_eq!(
            Handshake::initiator(KeyPair::generate())
                .read_msg2(&[0u8; 10])
                .unwrap_err(),
            NoiseError::Order("mensagem 2")
        );
    }

    #[test]
    fn pinned_keys_make_the_handshake_deterministic() {
        let run = || {
            let mut init = Handshake::initiator(KeyPair::from_secret([1; 32]));
            let mut resp = Handshake::responder(KeyPair::from_secret([2; 32]));
            let m1 = init
                .write_msg1(b"x", Some(KeyPair::from_secret([3; 32])))
                .unwrap();
            resp.read_msg1(&m1).unwrap();
            let m2 = resp
                .write_msg2(b"y", Some(KeyPair::from_secret([4; 32])))
                .unwrap();
            init.read_msg2(&m2).unwrap();
            let (m3, t) = init.write_msg3(b"z").unwrap();
            (m1, m2, m3, t.handshake_hash)
        };
        let a = run();
        let b = run();
        assert_eq!(a.0, b.0);
        assert_eq!(a.1, b.1);
        assert_eq!(a.2, b.2);
        assert_eq!(a.3, b.3);
    }
}
