/*
 * Minimal mbedTLS configuration for the libsrt encryption layer (haicrypt) in gammity.
 *
 * haicrypt needs: AES (ECB for key wrapping, CTR for payload encryption), PBKDF2-HMAC-SHA1
 * (passphrase to key-encrypting key) and a CTR-DRBG seeded from the platform entropy source
 * (session keys and salt). No TLS, X.509, bignum or PSA code is built.
 *
 * It shadows the upstream mbedtls/mbedtls_config.h: build.rs puts this directory first on
 * the include path of both the mbedTLS sources and libsrt, so the structure layouts agree.
 */
#ifndef GAMMITY_MBEDTLS_CONFIG_H
#define GAMMITY_MBEDTLS_CONFIG_H

/* System support */
#define MBEDTLS_HAVE_ASM

/* AES with hardware acceleration where available (detected at runtime) */
#define MBEDTLS_AES_C
#define MBEDTLS_AESNI_C
#define MBEDTLS_AESCE_C
#define MBEDTLS_CIPHER_MODE_CTR

/* Hashes and HMAC */
#define MBEDTLS_MD_C
#define MBEDTLS_SHA1_C
#define MBEDTLS_SHA256_C
#define MBEDTLS_SHA512_C

/* PBKDF2 */
#define MBEDTLS_PKCS5_C

/* Random numbers */
#define MBEDTLS_ENTROPY_C
#define MBEDTLS_CTR_DRBG_C

#endif /* GAMMITY_MBEDTLS_CONFIG_H */
