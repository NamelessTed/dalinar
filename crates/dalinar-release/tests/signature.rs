//! Release signatures and package names: what Self-Update accepts as a
//! genuine release, checked against a real minisign signature and our own
//! test signer.

use dalinar_release::sign::ReleaseSigner;
use dalinar_release::{PackageFile, ReleaseSignature, SignatureError, TrustedKey};

/// A real minisign key and pre-hashed signature of the 4 bytes `test`
/// (from minisign's own test vectors, via rust-minisign-verify).
const MINISIGN_PUB: &str = "untrusted comment: minisign public key E7620F1842B4E81F\n\
RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3\n";
const MINISIGN_SIG: &str = "untrusted comment: signature from minisign secret key\n\
RUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=\n\
trusted comment: timestamp:1556193335\tfile:test\n\
y/rUw2y8/hOUYjZU71eHp/Wo1KZ40fGy2VJEDl34XMJM+TX48Ss/17u3IvIfbVR1FkZZSNCisQbuQY+bHwhEBg==\n";

fn verify(key: &TrustedKey, sig: &str, name: &str, data: &[u8]) -> Result<(), SignatureError> {
    let sig = ReleaseSignature::parse(sig)?;
    let mut v = key.verify_file(&sig, name)?;
    v.update(data);
    v.finish()
}

fn signer(n: u8) -> ReleaseSigner {
    ReleaseSigner::from_seed([n; 32], [n; 8])
}

#[test]
fn accepts_a_real_minisign_signature() {
    let key = TrustedKey::parse(MINISIGN_PUB).unwrap();
    assert_eq!(key.key_id_hex(), "E7620F1842B4E81F");
    assert_eq!(verify(&key, MINISIGN_SIG, "test", b"test"), Ok(()));
    // The bare key line works too (that's what the config holds).
    let bare =
        TrustedKey::parse("RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3").unwrap();
    assert_eq!(verify(&bare, MINISIGN_SIG, "test", b"test"), Ok(()));
}

#[test]
fn refuses_changed_bytes() {
    let key = TrustedKey::parse(MINISIGN_PUB).unwrap();
    assert_eq!(
        verify(&key, MINISIGN_SIG, "test", b"Test"),
        Err(SignatureError::Invalid)
    );
}

#[test]
fn refuses_a_signature_moved_onto_another_file_name() {
    let key = TrustedKey::parse(MINISIGN_PUB).unwrap();
    assert_eq!(
        verify(&key, MINISIGN_SIG, "test2", b"test"),
        Err(SignatureError::WrongFile)
    );
    assert_eq!(
        verify(&key, MINISIGN_SIG, "tes", b"test"),
        Err(SignatureError::WrongFile)
    );
}

#[test]
fn refuses_an_edited_trusted_comment() {
    let key = TrustedKey::parse(MINISIGN_PUB).unwrap();
    let edited = MINISIGN_SIG.replace("file:test", "file:dalinar-9-1-x86_64.pkg.tar.zst");
    assert_eq!(
        verify(&key, &edited, "dalinar-9-1-x86_64.pkg.tar.zst", b"test"),
        Err(SignatureError::Invalid)
    );
}

#[test]
fn refuses_another_key() {
    let other = TrustedKey::parse(&signer(7).public_key()).unwrap();
    assert_eq!(
        verify(&other, MINISIGN_SIG, "test", b"test"),
        Err(SignatureError::WrongKey)
    );
}

#[test]
fn refuses_a_same_id_key_with_other_bytes() {
    // An attacker can copy the key id; the key itself still decides.
    let fake = ReleaseSigner::from_seed([9; 32], 0xE7620F1842B4E81Fu64.to_le_bytes());
    let fake_key = TrustedKey::parse(&fake.public_key()).unwrap();
    assert_eq!(
        verify(&fake_key, MINISIGN_SIG, "test", b"test"),
        Err(SignatureError::Invalid)
    );
}

#[test]
fn refuses_legacy_and_garbage_signatures() {
    let legacy = "untrusted comment: x\n\
RWQf6LRCGA9i59SLOFxz6NxvASXDJeRtuZykwQepbDEGt87ig1BNpWaVWuNrm73YiIiJbq71Wi+dP9eKL8OC351vwIasSSbXxwA=\n\
trusted comment: timestamp:1555779966\tfile:test\n\
QtKMXWyYcwdpZAlPF7tE2ENJkRd1ujvKjlj1m9RtHTBnZPa5WKU5uWRs5GoP5M/VqE81QFuMKI5k/SfNQUaOAA==\n";
    assert_eq!(
        ReleaseSignature::parse(legacy).unwrap_err(),
        SignatureError::Legacy
    );
    for bad in ["", "hello", "untrusted comment: x\nnot base64\n"] {
        assert!(matches!(
            ReleaseSignature::parse(bad),
            Err(SignatureError::Malformed(_))
        ));
    }
    assert!(TrustedKey::parse("RWQ").is_err());
}

#[test]
fn the_test_signer_makes_signatures_minisign_accepts() {
    let s = signer(3);
    let key = TrustedKey::parse(&s.public_key()).unwrap();
    let name = "dalinar-0.2.0-1-x86_64.pkg.tar.zst";
    let sig = s.sign(name, b"package bytes");
    assert_eq!(verify(&key, &sig, name, b"package bytes"), Ok(()));
    assert_eq!(
        verify(&key, &sig, name, b"package bytez"),
        Err(SignatureError::Invalid)
    );
}

#[test]
fn parses_release_package_names() {
    let p = PackageFile::parse("dalinar-0.1.0.r120.gabcdef0-1-x86_64.pkg.tar.zst").unwrap();
    assert_eq!(p.version(), "0.1.0.r120.gabcdef0-1");
    assert_eq!(
        p.signature_name(),
        "dalinar-0.1.0.r120.gabcdef0-1-x86_64.pkg.tar.zst.minisig"
    );
    assert_eq!(
        PackageFile::parse("dalinar-2.0-1.1-any.pkg.tar.zst")
            .unwrap()
            .version(),
        "2.0-1.1"
    );
    for bad in [
        "glibc-2.40-1-x86_64.pkg.tar.zst",
        "dalinar-extra-1.0-1-x86_64.pkg.tar.zst",
        "dalinar-1.0-1-x86_64.pkg.tar.xz",
        "dalinar-1.0-1-aarch64.pkg.tar.zst",
        "dalinar-1.0-x86_64.pkg.tar.zst",
        "dalinar-1:1.0-1-x86_64.pkg.tar.zst",
        "dalinar-../../x-1-x86_64.pkg.tar.zst",
        "dalinar-1.0-1-x86_64.pkg.tar.zst/",
        "../dalinar-1.0-1-x86_64.pkg.tar.zst",
        "dalinar-1.0-a-x86_64.pkg.tar.zst",
        "dalinar-.1-1-x86_64.pkg.tar.zst",
    ] {
        assert!(PackageFile::parse(bad).is_err(), "{bad} should be refused");
    }
}
