//! Sign-in against a real directory server (ADR 0079). Needs one; without the environment
//! variables the test does nothing. A throwaway OpenLDAP with the entries this test expects:
//! `tools/ldap-testserver-setup.sh`.
//!
//! - `FLOWN6_TEST_LDAPS`: `ldaps://localhost:13636`
//! - `FLOWN6_TEST_LDAP`: `ldap://localhost:13389` (StartTLS)
//! - `FLOWN6_TEST_LDAP_CA`: PEM file of the server's certificate authority

#![allow(clippy::unwrap_used, clippy::expect_used)]

use flown6_net::browser::{BrowserConfig, Grant, LdapConfig, principal_matches};
use flown6_net::ldap::{AuthError, authenticate};

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

#[tokio::test]
async fn people_sign_in_and_bring_their_groups() {
    let (Some(ldaps), Some(ca)) = (env("FLOWN6_TEST_LDAPS"), env("FLOWN6_TEST_LDAP_CA")) else {
        eprintln!("skipped: no test directory server");
        return;
    };
    // Entry searched with a service account, groups by filter.
    let service = LdapConfig {
        url: ldaps.clone(),
        start_tls: true,
        ca_file: ca.clone(),
        bind_dn: "cn=admin,dc=example,dc=org".into(),
        bind_password: "adminpw".into(),
        base_dn: "dc=example,dc=org".into(),
        user_filter: "(uid={user})".into(),
        group_filter: "(member={dn})".into(),
        ..Default::default()
    };
    let alice = authenticate(&service, "Alice@example.org", "alice-secret")
        .await
        .expect("alice signs in");
    assert_eq!(alice.login, "alice");
    assert_eq!(alice.name, "Alice Example (Forensics)");
    assert_eq!(alice.dn, "uid=alice,ou=people,dc=example,dc=org");
    assert_eq!(alice.groups.len(), 2, "{:?}", alice.groups);
    assert!(principal_matches("group:forensics", &alice));
    assert!(principal_matches("group:Case 17 (ext)", &alice));

    let bob = authenticate(&service, "bob", "bob-secret")
        .await
        .expect("bob");
    assert_eq!(bob.name, "Bob Example");
    assert!(!principal_matches("group:Forensics", &bob));

    // Rights follow the groups.
    let rights = BrowserConfig {
        grants: vec![Grant {
            case: "/cases/a".into(),
            principals: vec!["group:Forensics".into()],
            readers: vec![],
        }],
        ..Default::default()
    };
    assert!(rights.may_open(&alice, "/cases/a"));
    assert!(!rights.may_open(&bob, "/cases/a"));

    // Wrong password, unknown person, attempt to widen the filter: all the same answer.
    for (user, password) in [
        ("alice", "wrong"),
        ("nobody", "alice-secret"),
        ("*", "alice-secret"),
        ("alice)(uid=*", "alice-secret"),
        ("alice", ""),
    ] {
        assert!(
            matches!(
                authenticate(&service, user, password).await,
                Err(AuthError::Rejected)
            ),
            "{user}"
        );
    }
    let mut broken = service.clone();
    broken.bind_password = "nope".into();
    assert!(matches!(
        authenticate(&broken, "alice", "alice-secret").await,
        Err(AuthError::Unavailable(_))
    ));

    // Bind name from a pattern, no service account.
    let direct = LdapConfig {
        user_bind: "uid={user},ou=people,dc=example,dc=org".into(),
        bind_dn: String::new(),
        bind_password: String::new(),
        ..service.clone()
    };
    let alice2 = authenticate(&direct, "alice", "alice-secret")
        .await
        .expect("direct bind");
    assert_eq!(alice2.groups, alice.groups);
    assert!(matches!(
        authenticate(&direct, "alice", "wrong").await,
        Err(AuthError::Rejected)
    ));

    // The server's certificate is checked: without its certificate authority no sign-in.
    let untrusted = LdapConfig {
        ca_file: String::new(),
        ..service.clone()
    };
    assert!(matches!(
        authenticate(&untrusted, "alice", "alice-secret").await,
        Err(AuthError::Unavailable(_))
    ));

    // StartTLS on the plain port.
    if let Some(plain) = env("FLOWN6_TEST_LDAP") {
        let starttls = LdapConfig {
            url: plain,
            ..service.clone()
        };
        let a = authenticate(&starttls, "alice", "alice-secret")
            .await
            .expect("StartTLS");
        assert_eq!(a.login, "alice");
    }
}
