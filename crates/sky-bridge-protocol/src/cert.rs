use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    KeyUsagePurpose, SanType, date_time_ymd,
};
use rustls::ServerConfig;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::TlsAcceptor;

pub const DEFAULT_CERT_SUBDIR: &str = ".local/share/sky-bridge-certs";
pub const CA_CERT_FILENAME: &str = "sky-bridge-ca.pem";
pub const CA_KEY_FILENAME: &str = "sky-bridge-ca-key.pem";
pub const LEAF_CERT_FILENAME: &str = "chatgpt.com.pem";
pub const LEAF_KEY_FILENAME: &str = "chatgpt.com-key.pem";

/// Leaf certificate validity issued by `rcgen`: 90 days (`now - 1d` .. `now + 89d`),
/// strictly below Apple `SecTrust` (398-day) and CA/B Forum SC-081 (200-day) caps.
pub const LEAF_VALIDITY_DAYS: i64 = 90;
/// Maximum accepted leaf validity before `ensure_local_tls_certs` automatically re-issues
/// `chatgpt.com.pem` from the existing trusted Root CA.
pub const MAX_ACCEPTED_LEAF_VALIDITY_DAYS: i64 = 180;
const MIN_REMAINING_VALIDITY_SECS: i64 = 7 * 86_400;

/// Paths and PEM material for the pure-Rust local Root CA and `chatgpt.com` leaf certificate.
#[derive(Debug, Clone)]
pub struct LocalTlsCertBundle {
    pub cert_dir: PathBuf,
    pub ca_cert_path: PathBuf,
    pub ca_key_path: PathBuf,
    pub leaf_cert_path: PathBuf,
    pub leaf_key_path: PathBuf,
    pub ca_cert_pem: String,
    pub leaf_cert_pem: String,
    pub leaf_key_pem: String,
    pub newly_generated: bool,
}

impl LocalTlsCertBundle {
    pub fn build_tls_acceptor(&self) -> Result<TlsAcceptor> {
        build_rustls_tls_acceptor(&self.leaf_cert_pem, &self.leaf_key_pem)
    }
}

/// Resolve `$SKY_BRIDGE_CERT_DIR` or `$HOME/.local/share/sky-bridge-certs`.
pub fn default_cert_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("SKY_BRIDGE_CERT_DIR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(DEFAULT_CERT_SUBDIR);
    }
    PathBuf::from("/tmp/sky-bridge-certs")
}

/// Ensure valid local Root CA (`sky-bridge-ca.pem`) and 90-day `chatgpt.com` leaf cert (`chatgpt.com.pem`)
/// exist in `cert_dir`.
///
/// - If `sky-bridge-ca.pem` + `sky-bridge-ca-key.pem` already exist and are valid, the Root CA is
///   **never** overwritten (so macOS Keychain trust remains intact!).
/// - If `chatgpt.com.pem` is missing, expired, within 7 days of expiry, or has validity > 180 days,
///   a fresh 90-day leaf certificate is re-signed automatically using the existing Root CA key.
pub fn ensure_local_tls_certs(cert_dir: &Path) -> Result<LocalTlsCertBundle> {
    let ca_cert_path = cert_dir.join(CA_CERT_FILENAME);
    let ca_key_path = cert_dir.join(CA_KEY_FILENAME);
    let leaf_cert_path = cert_dir.join(LEAF_CERT_FILENAME);
    let leaf_key_path = cert_dir.join(LEAF_KEY_FILENAME);

    let now_unix = current_unix_secs();

    if ca_cert_path.exists() && ca_key_path.exists() {
        let ca_cert_pem = fs::read_to_string(&ca_cert_path)?;
        let ca_key_pem = fs::read_to_string(&ca_key_path)?;
        if parse_cert_chain_pem(&ca_cert_pem).is_ok() && KeyPair::from_pem(&ca_key_pem).is_ok() {
            if leaf_cert_path.exists() && leaf_key_path.exists() {
                let leaf_cert_pem = fs::read_to_string(&leaf_cert_path)?;
                let leaf_key_pem = fs::read_to_string(&leaf_key_path)?;
                if build_rustls_tls_acceptor(&leaf_cert_pem, &leaf_key_pem).is_ok()
                    && is_leaf_validity_compliant(&leaf_cert_pem, now_unix)
                {
                    return Ok(LocalTlsCertBundle {
                        cert_dir: cert_dir.to_path_buf(),
                        ca_cert_path,
                        ca_key_path,
                        leaf_cert_path,
                        leaf_key_path,
                        ca_cert_pem,
                        leaf_cert_pem,
                        leaf_key_pem,
                        newly_generated: false,
                    });
                }
            }

            // Re-issue ONLY the 90-day leaf cert using the existing trusted Root CA!
            return issue_leaf_with_existing_ca(cert_dir, ca_cert_pem, &ca_key_pem);
        }
    }

    generate_local_tls_certs(cert_dir)
}

fn build_ca_params() -> CertificateParams {
    let mut ca_params = CertificateParams::default();
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "SkyBridge Local Root CA");
    ca_params
        .distinguished_name
        .push(DnType::OrganizationName, "SkyBridge Local");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca_params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    ca_params.not_before = date_time_ymd(2025, 1, 1);
    ca_params.not_after = date_time_ymd(2035, 12, 31);
    ca_params
}

fn build_90_day_leaf_params(now_unix: i64) -> Result<CertificateParams> {
    let start_day = (now_unix.div_euclid(86_400)) - 1;
    let end_day = start_day + LEAF_VALIDITY_DAYS;
    let (y0, m0, d0) = civil_from_days(start_day);
    let (y1, m1, d1) = civil_from_days(end_day);

    let mut leaf_params = CertificateParams::default();
    leaf_params
        .distinguished_name
        .push(DnType::CommonName, "chatgpt.com");
    leaf_params
        .distinguished_name
        .push(DnType::OrganizationName, "SkyBridge Local Gateway");
    leaf_params.is_ca = IsCa::ExplicitNoCa;
    leaf_params.use_authority_key_identifier_extension = true;
    leaf_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    leaf_params.subject_alt_names = vec![
        SanType::DnsName("chatgpt.com".try_into()?),
        SanType::DnsName("*.chatgpt.com".try_into()?),
        SanType::DnsName("localhost".try_into()?),
        SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        SanType::IpAddress(IpAddr::V6(Ipv6Addr::LOCALHOST)),
    ];
    leaf_params.not_before = date_time_ymd(y0, m0, d0);
    leaf_params.not_after = date_time_ymd(y1, m1, d1);
    Ok(leaf_params)
}

fn issue_leaf_with_existing_ca(
    cert_dir: &Path,
    existing_ca_cert_pem: String,
    existing_ca_key_pem: &str,
) -> Result<LocalTlsCertBundle> {
    fs::create_dir_all(cert_dir)
        .with_context(|| format!("failed creating cert directory {}", cert_dir.display()))?;

    let ca_key = KeyPair::from_pem(existing_ca_key_pem)
        .context("failed parsing existing sky-bridge-ca-key.pem")?;
    let ca_issuer = build_ca_params()
        .self_signed(&ca_key)
        .context("failed reconstructing CA signer from existing CA key")?;

    let leaf_key = KeyPair::generate().context("failed generating leaf ECDSA keypair")?;
    let leaf_params = build_90_day_leaf_params(current_unix_secs())?;
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &ca_issuer, &ca_key)
        .context("failed signing 90-day chatgpt.com leaf cert with existing Root CA")?;

    // Preserve the exact on-disk Root CA certificate in the full-chain PEM without touching sky-bridge-ca.pem!
    let leaf_cert_pem = format!("{}{}", leaf_cert.pem(), existing_ca_cert_pem);
    let leaf_key_pem = leaf_key.serialize_pem();

    let ca_cert_path = cert_dir.join(CA_CERT_FILENAME);
    let ca_key_path = cert_dir.join(CA_KEY_FILENAME);
    let leaf_cert_path = cert_dir.join(LEAF_CERT_FILENAME);
    let leaf_key_path = cert_dir.join(LEAF_KEY_FILENAME);

    fs::write(&leaf_cert_path, &leaf_cert_pem)?;
    write_private_key_0600(&leaf_key_path, &leaf_key_pem)?;

    Ok(LocalTlsCertBundle {
        cert_dir: cert_dir.to_path_buf(),
        ca_cert_path,
        ca_key_path,
        leaf_cert_path,
        leaf_key_path,
        ca_cert_pem: existing_ca_cert_pem,
        leaf_cert_pem,
        leaf_key_pem,
        newly_generated: true,
    })
}

/// Generate a fresh pure-Rust ECDSA P-256 Root CA (`sky-bridge-ca.pem`) and macOS `SecTrust`-compliant
/// 90-day `chatgpt.com` SAN leaf certificate (`chatgpt.com.pem` / `chatgpt.com-key.pem`).
pub fn generate_local_tls_certs(cert_dir: &Path) -> Result<LocalTlsCertBundle> {
    fs::create_dir_all(cert_dir)
        .with_context(|| format!("failed creating cert directory {}", cert_dir.display()))?;

    // 1. Generate Root CA
    let ca_key = KeyPair::generate().context("failed generating CA ECDSA keypair")?;
    let ca_cert = build_ca_params()
        .self_signed(&ca_key)
        .context("failed self-signing local Root CA")?;

    // 2. Generate 90-day Apple SecTrust / CA/B SC-081 compliant leaf cert (ServerAuth EKU, SANs, SKI + AKI)
    let leaf_key = KeyPair::generate().context("failed generating leaf ECDSA keypair")?;
    let leaf_params = build_90_day_leaf_params(current_unix_secs())?;
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &ca_cert, &ca_key)
        .context("failed signing chatgpt.com leaf cert with local Root CA")?;

    let ca_cert_pem = ca_cert.pem();
    let ca_key_pem = ca_key.serialize_pem();
    // Include leaf + CA chain in `chatgpt.com.pem` for clean full-chain TLS handshakes.
    let leaf_cert_pem = format!("{}{}", leaf_cert.pem(), ca_cert_pem);
    let leaf_key_pem = leaf_key.serialize_pem();

    let ca_cert_path = cert_dir.join(CA_CERT_FILENAME);
    let ca_key_path = cert_dir.join(CA_KEY_FILENAME);
    let leaf_cert_path = cert_dir.join(LEAF_CERT_FILENAME);
    let leaf_key_path = cert_dir.join(LEAF_KEY_FILENAME);

    fs::write(&ca_cert_path, &ca_cert_pem)?;
    write_private_key_0600(&ca_key_path, &ca_key_pem)?;
    fs::write(&leaf_cert_path, &leaf_cert_pem)?;
    write_private_key_0600(&leaf_key_path, &leaf_key_pem)?;

    Ok(LocalTlsCertBundle {
        cert_dir: cert_dir.to_path_buf(),
        ca_cert_path,
        ca_key_path,
        leaf_cert_path,
        leaf_key_path,
        ca_cert_pem,
        leaf_cert_pem,
        leaf_key_pem,
        newly_generated: true,
    })
}

fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(1_775_000_000)
}

/// Convert Unix epoch days (`1970-01-01` = `0`) to Gregorian `(year, month 1..=12, day 1..=31)`.
fn civil_from_days(z: i64) -> (i32, u8, u8) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = y + i64::from(m <= 2);
    (year as i32, m as u8, d as u8)
}

/// Convert Gregorian `(year, month 1..=12, day 1..=31)` to Unix epoch days (`1970-01-01` = `0`).
fn days_from_civil(year: i32, month: u8, day: u8) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Extract `(not_before_unix, not_after_unix)` directly from an X.509 leaf DER certificate's `Validity` ASN.1 sequence.
pub fn parse_x509_validity_unix(cert_der: &[u8]) -> Result<(i64, i64)> {
    let (_, cert_body, _) = read_der_tlv(cert_der)?;
    let (tbs_tag, tbs_body, _) = read_der_tlv(cert_body)?;
    if tbs_tag != 0x30 {
        bail!("X.509 TBSCertificate is not a SEQUENCE");
    }
    let mut rest = tbs_body;
    let (first_tag, _, after_first) = read_der_tlv(rest)?;
    // Optional `[0] EXPLICIT Version` (`0xA0`); if present, next field is `serialNumber`.
    if first_tag == 0xA0 {
        rest = after_first;
        let (_, _, after_serial) = read_der_tlv(rest)?;
        rest = after_serial;
    } else {
        rest = after_first;
    }
    // Skip `signature` (AlgorithmIdentifier) and `issuer` (Name)
    let (_, _, after_sig) = read_der_tlv(rest)?;
    let (_, _, after_issuer) = read_der_tlv(after_sig)?;
    let (val_tag, val_body, _) = read_der_tlv(after_issuer)?;
    if val_tag != 0x30 {
        bail!("X.509 Validity is not a SEQUENCE (tag=0x{val_tag:02x})");
    }
    let (nb_tag, nb_val, after_nb) = read_der_tlv(val_body)?;
    let (na_tag, na_val, _) = read_der_tlv(after_nb)?;
    let nb = parse_asn1_time_unix(nb_tag, nb_val)?;
    let na = parse_asn1_time_unix(na_tag, na_val)?;
    Ok((nb, na))
}

fn is_leaf_validity_compliant(leaf_cert_pem: &str, now_unix: i64) -> bool {
    let Ok(certs) = parse_cert_chain_pem(leaf_cert_pem) else {
        return false;
    };
    let Ok((nb, na)) = parse_x509_validity_unix(certs[0].as_ref()) else {
        return false;
    };
    let span_secs = na - nb;
    span_secs > 0
        && span_secs <= MAX_ACCEPTED_LEAF_VALIDITY_DAYS * 86_400
        && now_unix >= nb
        && (now_unix + MIN_REMAINING_VALIDITY_SECS) < na
}

fn read_der_tlv(input: &[u8]) -> Result<(u8, &[u8], &[u8])> {
    if input.len() < 2 {
        bail!("truncated DER TLV");
    }
    let tag = input[0];
    let len_byte = input[1];
    let (len, hdr_len) = if (len_byte & 0x80) == 0 {
        (len_byte as usize, 2usize)
    } else {
        let count = (len_byte & 0x7F) as usize;
        if count == 0 || count > 4 || input.len() < 2 + count {
            bail!("invalid DER length octets");
        }
        let mut l = 0usize;
        for &b in &input[2..2 + count] {
            l = (l << 8) | (b as usize);
        }
        (l, 2 + count)
    };
    if input.len() < hdr_len + len {
        bail!("DER value exceeds buffer");
    }
    Ok((tag, &input[hdr_len..hdr_len + len], &input[hdr_len + len..]))
}

fn parse_asn1_time_unix(tag: u8, bytes: &[u8]) -> Result<i64> {
    let s = std::str::from_utf8(bytes)
        .map_err(|_| anyhow!("non-UTF8 ASN.1 time"))?
        .trim_end_matches('Z');
    let (year, rest) = match tag {
        0x17 => {
            // UTCTime: YYMMDDHHMMSS
            if s.len() < 12 {
                bail!("invalid UTCTime `{s}`");
            }
            let yy: i32 = s[0..2].parse()?;
            let y = if yy >= 50 { 1900 + yy } else { 2000 + yy };
            (y, &s[2..])
        }
        0x18 => {
            // GeneralizedTime: YYYYMMDDHHMMSS
            if s.len() < 14 {
                bail!("invalid GeneralizedTime `{s}`");
            }
            let y: i32 = s[0..4].parse()?;
            (y, &s[4..])
        }
        _ => bail!("unexpected ASN.1 Time tag 0x{tag:02x}"),
    };
    let month: u8 = rest[0..2].parse()?;
    let day: u8 = rest[2..4].parse()?;
    let hour: i64 = rest[4..6].parse()?;
    let min: i64 = rest[6..8].parse()?;
    let sec: i64 = rest[8..10].parse()?;
    Ok(days_from_civil(year, month, day) * 86_400 + hour * 3600 + min * 60 + sec)
}

fn write_private_key_0600(path: &Path, pem: &str) -> Result<()> {
    fs::write(path, pem)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o600);
        fs::set_permissions(path, perms)?;
    }
    Ok(())
}

pub fn parse_cert_chain_pem(cert_pem: &str) -> Result<Vec<CertificateDer<'static>>> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_pem.as_bytes())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| anyhow!("invalid X.509 PEM certificate chain: {e}"))?;
    if certs.is_empty() {
        bail!("no X.509 certificates found in PEM");
    }
    Ok(certs)
}

pub fn build_rustls_tls_acceptor(leaf_cert_pem: &str, leaf_key_pem: &str) -> Result<TlsAcceptor> {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let certs = parse_cert_chain_pem(leaf_cert_pem)?;
    let key = PrivateKeyDer::from_pem_slice(leaf_key_pem.as_bytes())
        .map_err(|e| anyhow!("invalid private key PEM: {e}"))?;

    let mut cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| anyhow!("rustls protocol config failed: {e}"))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| anyhow!("rustls cert/key mismatch: {e}"))?;

    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(cfg)))
}

pub fn load_rustls_tls_acceptor(cert_path: &Path, key_path: &Path) -> Result<TlsAcceptor> {
    let cert_pem = fs::read_to_string(cert_path)
        .with_context(|| format!("failed reading TLS cert {}", cert_path.display()))?;
    let key_pem = fs::read_to_string(key_path)
        .with_context(|| format!("failed reading TLS key {}", key_path.display()))?;
    build_rustls_tls_acceptor(&cert_pem, &key_pem)
}
