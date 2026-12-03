/*
 * Minimal mbedTLS configuration for the libsrt encryption layer (haicrypt) and the librist
 * PSK encryption in gammity.
 *
 * haicrypt needs AES (ECB for key wrapping, CTR for payload encryption), PBKDF2-HMAC-SHA1
 * (passphrase to key-encrypting key) and a CTR-DRBG seeded from the platform entropy source
 * (session keys and salt). librist's PSK mode needs AES-CTR, PBKDF2-HMAC-SHA256 and the
 * same CTR-DRBG. No TLS, X.509, bignum or PSA code is built (so no SRP in librist).
 *
 * It shadows the upstream mbedtls/mbedtls_config.h: the build scripts put this directory
 * first on the include path of the mbedTLS sources, libsrt and librist, so the structure
 * layouts agree.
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
