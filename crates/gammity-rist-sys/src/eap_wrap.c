/*
 * librist's EAP/SRP implementation (src/proto/eap.c, unmodified) compiled as part of this
 * file, so the accessor below can read the private `struct eapsrp_ctx`. The vendored sources
 * stay untouched; this file replaces eap.c in the build (see build.rs).
 */
#include "proto/eap.c"

/*
 * The SRP user name a connected peer authenticated with (authenticator side), or NULL when
 * the peer has no EAP context or is not authenticated (yet). The string lives as long as
 * the peer; call it from a librist callback (the same thread that runs the EAP exchange).
 */
const char *gammity_rist_peer_srp_username(const struct rist_peer *peer)
{
    if (peer == NULL || peer->eap_ctx == NULL)
        return NULL;
    if (peer->eap_ctx->config.role != EAP_ROLE_AUTHENTICATOR)
        return NULL;
    if (!eap_is_authenticated(peer->eap_ctx))
        return NULL;
    return peer->eap_ctx->config.username;
}
