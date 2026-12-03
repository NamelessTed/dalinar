//! The certificate network access is served with: self-signed, generated
//! by Dalinar the first time network access is switched on, and kept (so
//! its fingerprint stays the same for front-ends that pinned it).
//!
//! `secrets/tls-key.pem` (0600) and `secrets/tls-cert.pem`. Names: the
//! Host's hostname, `<hostname>.local`, `localhost`, loopback and the
//! Host's addresses when the certificate was made.

use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;

use rcgen::{CertificateParams, DnType, KeyPair, SanType};
use rustls::ServerConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use sha2::{Digest, Sha256};

use crate::secrets::write_private;

const CERT_FILE: &str = "tls-cert.pem";
const KEY_FILE: &str = "tls-key.pem";

/// A loaded certificate, ready to serve.
pub struct Certificate {
    pub pem: String,
    /// SHA-256 of the DER certificate, `AB:CD:…` (as browsers show it).
    pub sha256_fingerprint: String,
    pub server_config: Arc<ServerConfig>,
}

/// Load the saved certificate, if there is a usable one.
pub fn load(dir: &Path) -> Option<Certificate> {
    let cert = std::fs::read_to_string(dir.join(CERT_FILE)).ok()?;
    let key = std::fs::read_to_string(dir.join(KEY_FILE)).ok()?;
    match build(&cert, &key) {
        Ok(c) => Some(c),
        Err(e) => {
            tracing::warn!("the saved TLS certificate is unusable ({e}); a new one will be made");
            None
        }
    }
}

/// Make and save a new self-signed certificate.
pub fn generate(dir: &Path, hostname: &str, ips: &[IpAddr]) -> Result<Certificate, String> {
    let mut names = vec!["localhost".to_owned()];
    if !hostname.is_empty() && hostname != "localhost" {
        names.insert(0, hostname.to_owned());
        names.insert(1, format!("{hostname}.local"));
    }
    let mut params = CertificateParams::new(names).map_err(|e| e.to_string())?;
    let mut all_ips: Vec<IpAddr> = vec![
        std::net::Ipv4Addr::LOCALHOST.into(),
        std::net::Ipv6Addr::LOCALHOST.into(),
    ];
    for ip in ips {
        if !all_ips.contains(ip) {
            all_ips.push(*ip);
        }
    }
    params
        .subject_alt_names
        .extend(all_ips.into_iter().map(SanType::IpAddress));
    params
        .distinguished_name
        .push(DnType::CommonName, format!("Dalinar on {hostname}"));
    params
        .distinguished_name
        .push(DnType::OrganizationName, "Dalinar (self-signed)");
    let key = KeyPair::generate().map_err(|e| e.to_string())?;
    let cert = params.self_signed(&key).map_err(|e| e.to_string())?;
    let (cert_pem, key_pem) = (cert.pem(), key.serialize_pem());
    let loaded = build(&cert_pem, &key_pem)?;
    write_private(dir, KEY_FILE, key_pem.as_bytes()).map_err(|e| e.to_string())?;
    write_private(dir, CERT_FILE, cert_pem.as_bytes()).map_err(|e| e.to_string())?;
    Ok(loaded)
}

fn build(cert_pem: &str, key_pem: &str) -> Result<Certificate, String> {
    let cert = CertificateDer::from_pem_slice(cert_pem.as_bytes()).map_err(|e| e.to_string())?;
    let key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes()).map_err(|e| e.to_string())?;
    let sha256_fingerprint = Sha256::digest(&cert)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .map_err(|e| e.to_string())?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Certificate {
        pem: cert_pem.to_owned(),
        sha256_fingerprint,
        server_config: Arc::new(config),
    })
}
