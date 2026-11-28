#!/bin/sh
# Test directory server: slapd with TLS, two people, two groups – the entries that
# crates/flown6-net/tests/ldap_live.rs expects (ADR 0079). Runs inside a throwaway container and
# writes the CA certificate to /out:
#
#   mkdir -p /tmp/ldap && docker run -d --rm --name flown6-ldap -p 13389:389 -p 13636:636 \
#     -v "$PWD/tools/ldap-testserver-setup.sh:/setup.sh:ro" -v /tmp/ldap:/out debian:trixie sh /setup.sh
#   # wait for READY in `docker logs flown6-ldap`, then:
#   FLOWN6_TEST_LDAPS=ldaps://localhost:13636 FLOWN6_TEST_LDAP=ldap://localhost:13389 \
#     FLOWN6_TEST_LDAP_CA=/tmp/ldap/ca.pem cargo test -p flown6-net --test ldap_live
set -e
export DEBIAN_FRONTEND=noninteractive
echo "slapd slapd/domain string example.org" | debconf-set-selections
echo "slapd shared/organization string Example" | debconf-set-selections
echo "slapd slapd/password1 password adminpw" | debconf-set-selections
echo "slapd slapd/password2 password adminpw" | debconf-set-selections
apt-get update -qq >/dev/null
apt-get install -y -qq slapd ldap-utils openssl >/dev/null
cd /etc/ldap
openssl req -x509 -newkey rsa:2048 -nodes -days 30 -keyout ca.key -out ca.pem -subj "/CN=Test CA" 2>/dev/null
openssl req -newkey rsa:2048 -nodes -keyout srv.key -out srv.csr -subj "/CN=localhost" 2>/dev/null
printf "subjectAltName=DNS:localhost,IP:127.0.0.1\n" > san.cnf
openssl x509 -req -in srv.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 30 -out srv.pem -extfile san.cnf 2>/dev/null
chown openldap ca.pem srv.pem srv.key
cp ca.pem /out/ca.pem
chmod 644 /out/ca.pem
ulimit -n 1024
mkdir -p /run/slapd && chown openldap:openldap /run/slapd
slapd -h "ldapi:///" -u openldap -g openldap
sleep 1
ldapmodify -Q -Y EXTERNAL -H ldapi:/// <<LDIF
dn: cn=config
changetype: modify
replace: olcTLSCACertificateFile
olcTLSCACertificateFile: /etc/ldap/ca.pem
-
replace: olcTLSCertificateKeyFile
olcTLSCertificateKeyFile: /etc/ldap/srv.key
-
replace: olcTLSCertificateFile
olcTLSCertificateFile: /etc/ldap/srv.pem
LDIF
ldapadd -x -D cn=admin,dc=example,dc=org -w adminpw -H ldapi:/// <<LDIF
dn: ou=people,dc=example,dc=org
objectClass: organizationalUnit
ou: people

dn: ou=groups,dc=example,dc=org
objectClass: organizationalUnit
ou: groups

dn: uid=alice,ou=people,dc=example,dc=org
objectClass: inetOrgPerson
uid: alice
cn: Alice Example
sn: Example
displayName: Alice Example (Forensics)
userPassword: alice-secret

dn: uid=bob,ou=people,dc=example,dc=org
objectClass: inetOrgPerson
uid: bob
cn: Bob Example
sn: Example
userPassword: bob-secret

dn: cn=Forensics,ou=groups,dc=example,dc=org
objectClass: groupOfNames
cn: Forensics
member: uid=alice,ou=people,dc=example,dc=org

dn: cn=Case 17 (ext),ou=groups,dc=example,dc=org
objectClass: groupOfNames
cn: Case 17 (ext)
member: uid=alice,ou=people,dc=example,dc=org
member: uid=bob,ou=people,dc=example,dc=org
LDIF
echo READY
# Restart in the foreground so TLS settings are certainly active.
kill "$(cat /run/slapd/slapd.pid)"; sleep 2
exec slapd -h "ldap://0.0.0.0:389/ ldaps://0.0.0.0:636/" -u openldap -g openldap -d 0
