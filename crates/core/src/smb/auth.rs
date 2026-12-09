//! Uwierzytelnianie NTLMv2 w kopercie SPNEGO oraz podpisy SMB 3.1.1.
use aes::Aes128;
use aes_gcm::aead::{AeadInPlace, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use hmac::{Hmac, Mac};
use md4::{Digest, Md4};
use md5::Md5;
use sha2::{Sha256, Sha512};

pub fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}
pub fn from_utf16(b: &[u8]) -> String {
    String::from_utf16_lossy(&b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>())
}
fn hmac_md5(k: &[u8], parts: &[&[u8]]) -> [u8; 16] {
    let mut m = <Hmac<Md5> as Mac>::new_from_slice(k).expect("hmac");
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().into()
}
fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut s: Vec<u8> = (0..=255).collect();
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j as usize);
    }
    let (mut i, mut j) = (0u8, 0u8);
    data.iter()
        .map(|b| {
            i = i.wrapping_add(1);
            j = j.wrapping_add(s[i as usize]);
            s.swap(i as usize, j as usize);
            b ^ s[s[i as usize].wrapping_add(s[j as usize]) as usize]
        })
        .collect()
}

// ---- SPNEGO ----

const OID_SPNEGO: &[u8] = &[0x06, 6, 0x2b, 6, 1, 5, 5, 2];
const OID_NTLM: &[u8] = &[0x06, 10, 0x2b, 6, 1, 4, 1, 0x82, 0x37, 2, 2, 10];

fn der(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut v = vec![tag];
    match body.len() {
        n if n < 128 => v.push(n as u8),
        n if n < 256 => v.extend([0x81, n as u8]),
        n => v.extend([0x82, (n >> 8) as u8, n as u8]),
    }
    v.extend(body);
    v
}
/// Oferta serwera: wyłącznie NTLM.
pub fn spnego_hint() -> Vec<u8> {
    let init = der(0x30, &der(0xa0, &der(0x30, OID_NTLM)));
    der(0x60, &[OID_SPNEGO, &der(0xa0, &init)].concat())
}
pub fn spnego_challenge(token: &[u8]) -> Vec<u8> {
    let b = [der(0xa0, &der(0x0a, &[1])), der(0xa1, OID_NTLM), der(0xa2, &der(0x04, token))].concat();
    der(0xa1, &der(0x30, &b))
}
pub fn spnego_done() -> Vec<u8> {
    der(0xa1, &der(0x30, &der(0xa0, &der(0x0a, &[0]))))
}

// ---- NTLM ----

pub enum Ntlm<'a> {
    Negotiate,
    Authenticate(&'a [u8]),
}
pub fn find_ntlm(blob: &[u8]) -> Option<Ntlm<'_>> {
    let i = blob.windows(8).position(|w| w == b"NTLMSSP\0")?;
    match blob.get(i + 8)? {
        1 => Some(Ntlm::Negotiate),
        3 => Some(Ntlm::Authenticate(&blob[i..])),
        _ => None,
    }
}
pub fn ntlm_challenge(challenge: &[u8; 8], now: u64) -> Vec<u8> {
    let name = utf16("XDRIVES");
    let mut info = vec![];
    for (id, v) in [(2u16, &name[..]), (1, &name), (4, &name), (3, &name), (7, &now.to_le_bytes())] {
        info.extend(id.to_le_bytes());
        info.extend((v.len() as u16).to_le_bytes());
        info.extend(v);
    }
    info.extend([0; 4]);
    let flags: u32 = 0x1 | 0x4 | 0x10 | 0x200 | 0x8000 | 0x2_0000 | 0x8_0000 | 0x80_0000 | 0x200_0000 | 0x2000_0000
        | 0x4000_0000 | 0x8000_0000;
    let mut m = b"NTLMSSP\0\x02\0\0\0".to_vec();
    let nl = (name.len() as u16).to_le_bytes();
    m.extend(nl);
    m.extend(nl);
    m.extend(56u32.to_le_bytes());
    m.extend(flags.to_le_bytes());
    m.extend(challenge);
    m.extend([0; 8]);
    let il = (info.len() as u16).to_le_bytes();
    m.extend(il);
    m.extend(il);
    m.extend((56 + name.len() as u32).to_le_bytes());
    m.extend([10, 0, 0x61, 0x58, 0, 0, 0, 15]);
    m.extend(name);
    m.extend(info);
    m
}
/// Sprawdza odpowiedź klienta; zwraca klucz sesji.
pub fn ntlm_verify(msg: &[u8], challenge: &[u8; 8], user: &str, pass: &str) -> Option<[u8; 16]> {
    let field = |o: usize| -> Option<&[u8]> {
        let len = u16::from_le_bytes(msg.get(o..o + 2)?.try_into().ok()?) as usize;
        let off = u32::from_le_bytes(msg.get(o + 4..o + 8)?.try_into().ok()?) as usize;
        msg.get(off..off.checked_add(len)?)
    };
    let (nt, domain, name, ekey) = (field(20)?, field(28)?, field(36)?, field(52)?);
    let flags = u32::from_le_bytes(msg.get(60..64)?.try_into().ok()?);
    if nt.len() < 24 || !from_utf16(name).eq_ignore_ascii_case(user) {
        return None;
    }
    let hash = Md4::digest(utf16(pass));
    let ntowf = hmac_md5(&hash, &[&utf16(&from_utf16(name).to_uppercase()), domain]);
    let (proof, temp) = nt.split_at(16);
    let mut m = <Hmac<Md5> as Mac>::new_from_slice(&ntowf).expect("hmac");
    m.update(challenge);
    m.update(temp);
    // Porównanie w stałym czasie.
    m.verify_slice(proof).ok()?;
    let base = hmac_md5(&ntowf, &[proof]);
    if flags & 0x4000_0000 != 0 && ekey.len() == 16 {
        rc4(&base, ekey).try_into().ok()
    } else {
        Some(base)
    }
}

// ---- podpisy ----

pub fn sha512(parts: &[&[u8]]) -> [u8; 64] {
    let mut h = Sha512::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}
/// SP800-108, tryb licznikowy, 128 bitów.
pub fn signing_key(session: &[u8; 16], preauth: &[u8; 64]) -> [u8; 16] {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(session).expect("hmac");
    m.update(&1u32.to_be_bytes());
    m.update(b"SMBSigningKey\0");
    m.update(&[0]);
    m.update(preauth);
    m.update(&128u32.to_be_bytes());
    m.finalize().into_bytes()[..16].try_into().expect("16")
}

pub struct Signer {
    gmac: Option<Box<Aes128Gcm>>,
    key: [u8; 16],
}
impl Signer {
    pub fn new(key: [u8; 16], gmac: bool) -> Self {
        Self { gmac: gmac.then(|| Box::new(Aes128Gcm::new(&key.into()))), key }
    }
    /// Podpis komunikatu z wyzerowanym polem podpisu (bajty 48..64).
    pub fn sign(&self, msg: &[u8], from_server: bool) -> [u8; 16] {
        match &self.gmac {
            Some(g) => {
                let cancel = msg[12] == 12 && msg[13] == 0;
                let mut n = [0u8; 12];
                n[..8].copy_from_slice(&msg[24..32]);
                n[8] = from_server as u8 | (cancel as u8) << 1;
                g.encrypt_in_place_detached(Nonce::from_slice(&n), msg, &mut []).map(Into::into).unwrap_or_default()
            }
            None => {
                let mut m = <cmac::Cmac<Aes128> as Mac>::new_from_slice(&self.key).expect("cmac");
                m.update(msg);
                m.finalize().into_bytes().into()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }
    #[test]
    fn ms_nlmp_vectors() {
        // MS-NLMP 4.2.4: User / Domain / Password.
        let h = Md4::digest(utf16("Password"));
        assert_eq!(hmac_md5(&h, &[&utf16("USER"), &utf16("Domain")]).to_vec(), hex("0c868a403bfd7a93a3001ef22ef02e3f"));
        assert_eq!(rc4(b"Key", b"Plaintext"), hex("bbf316e8d940af0ad3"));
    }
    #[test]
    fn rejects_bad_password() {
        let ch = [7; 8];
        let make = |pass: &str| {
            let nt = hmac_md5(&Md4::digest(utf16(pass)), &[&utf16("XD"), &[]]);
            let temp = [1u8; 40];
            let proof = hmac_md5(&nt, &[&ch, &temp]);
            let resp = [&proof[..], &temp].concat();
            let mut m = b"NTLMSSP\0\x03\0\0\0".to_vec();
            let mut pay: Vec<u8> = vec![];
            for f in [&[][..], &resp, &[], &utf16("xd"), &[], &[]] {
                let l = (f.len() as u16).to_le_bytes();
                m.extend(l);
                m.extend(l);
                m.extend((64 + pay.len() as u32).to_le_bytes());
                pay.extend(f);
            }
            m.extend(0u32.to_le_bytes());
            m.extend(pay);
            m
        };
        assert!(ntlm_verify(&make("good"), &ch, "xd", "good").is_some());
        assert!(ntlm_verify(&make("bad"), &ch, "xd", "good").is_none());
        assert!(ntlm_verify(b"NTLMSSP\0\x03", &ch, "xd", "good").is_none());
    }
}
