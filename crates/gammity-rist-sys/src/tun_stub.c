/*
 * Stand-in for librist's TUN device support (src/tun_linux.c, src/tun_darwin.c), which
 * gammity does not use: RIST carries transport streams here, never tunnelled IP. The
 * platform files need kernel headers that musl cross toolchains do not always ship, so they
 * are not vendored; every call fails with ENOTSUP.
 */
#include <errno.h>
#include <stddef.h>
#include <stdint.h>
#include "librist/tun.h"

int rist_tun_open(const char *requested_name, char *actual_name, size_t name_len)
{
    (void)requested_name;
    (void)actual_name;
    (void)name_len;
    errno = ENOTSUP;
    return -1;
}

void rist_tun_close(int fd)
{
    (void)fd;
}

int rist_tun_read(int fd, uint8_t *buf, size_t len)
{
    (void)fd;
    (void)buf;
    (void)len;
    errno = ENOTSUP;
    return -1;
}

int rist_tun_write(int fd, const uint8_t *buf, size_t len)
{
    (void)fd;
    (void)buf;
    (void)len;
    errno = ENOTSUP;
    return -1;
}

int rist_tun_set_ip(const char *dev, const char *ip, int prefix_len)
{
    (void)dev;
    (void)ip;
    (void)prefix_len;
    errno = ENOTSUP;
    return -1;
}

int rist_tun_set_mtu(const char *dev, int mtu)
{
    (void)dev;
    (void)mtu;
    errno = ENOTSUP;
    return -1;
}

int rist_tun_bring_up(const char *dev)
{
    (void)dev;
    errno = ENOTSUP;
    return -1;
}
