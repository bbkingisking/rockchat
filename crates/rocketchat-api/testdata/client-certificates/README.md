Throwaway certificates and keys for the tests in `src/tls.rs`, made with
OpenSSL for that alone and trusted by nothing: a client certificate for
"cecco" as PEM, as PKCS#12 (password `secret`; `-legacy` encryption; no
password) and with an encrypted key; and "bob" with an RSA key in PKCS#1.
