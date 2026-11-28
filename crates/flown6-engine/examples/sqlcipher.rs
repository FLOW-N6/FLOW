//! SQLCipher 4 tool for description files (the original stays untouched):
//!
//!   decrypt <keychain.plist> <db> <target> <account-pattern> [<access-group-pattern>] [plaintext_header]
//!       decrypt a copy (key from the keychain, format raw_with_salt), e.g. to look at the
//!       structure with `flowN6 inspect`/`sample --redact`.
//!   encrypt <plaintext.sqlite> <target> <key-hex-64> <salt-hex-32> [plaintext_header]
//!       encrypt a synthetic fixture; the plaintext DB needs 80 reserved bytes per page
//!       (sqlite3: `.filectrl reserve_bytes 80` before the first write).
//!
//!   cargo run -p flown6-engine --example sqlcipher -- decrypt …

use flown6_catalog::model::{Cipher, CipherKind, KeyFormat, KeySpec, KeychainQuery};
use flown6_engine::keychain::Keychain;
use std::path::Path;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("Hex"))
        .collect()
}

fn fail(m: &str) -> ! {
    eprintln!("{m}");
    std::process::exit(2)
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a.first().map(String::as_str) {
        Some("decrypt") if a.len() >= 5 => {
            let kc = Keychain::from_file(Path::new(&a[1]))
                .unwrap_or_else(|| fail("keychain not readable"));
            std::fs::copy(&a[2], &a[3]).unwrap_or_else(|e| fail(&e.to_string()));
            let wal = format!("{}-wal", a[2]);
            if Path::new(&wal).is_file() {
                std::fs::copy(&wal, format!("{}-wal", a[3]))
                    .unwrap_or_else(|e| fail(&e.to_string()));
            }
            let cipher = Cipher {
                kind: CipherKind::Sqlcipher4,
                plaintext_header: a.get(6).and_then(|s| s.parse().ok()).unwrap_or(32),
                key: KeySpec {
                    keychain: Some(KeychainQuery {
                        account: Some(a[4].clone()),
                        service: None,
                        access_group: a.get(5).filter(|s| !s.is_empty()).cloned(),
                    }),
                    file: None,
                    format: KeyFormat::RawWithSalt,
                },
            };
            match flown6_engine::sqlcipher::decrypt_copy(Path::new(&a[3]), &cipher, Some(&kc), None)
            {
                Ok(o) => println!("{o:?}"),
                Err(e) => fail(&e),
            }
        }
        Some("encrypt") if a.len() >= 5 => {
            let plain = std::fs::read(&a[1]).unwrap_or_else(|e| fail(&e.to_string()));
            let key: [u8; 32] = hex(&a[3])
                .try_into()
                .unwrap_or_else(|_| fail("key: 64 hex characters"));
            let salt: [u8; 16] = hex(&a[4])
                .try_into()
                .unwrap_or_else(|_| fail("salt: 32 hex characters"));
            let ph = a.get(5).and_then(|s| s.parse().ok()).unwrap_or(32);
            let enc = flown6_engine::sqlcipher::encrypt(&plain, &key, &salt, ph)
                .unwrap_or_else(|e| fail(&e));
            std::fs::write(&a[2], enc).unwrap_or_else(|e| fail(&e.to_string()));
            println!("ok");
        }
        _ => fail("usage: sqlcipher decrypt|encrypt … (see the file header)"),
    }
}
