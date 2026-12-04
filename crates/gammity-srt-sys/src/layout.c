/*
 * Layout facts of the libsrt C API, compared against the hand-written Rust definitions by
 * a unit test of gammity-srt-sys (no bindgen in the build).
 */
#include <stddef.h>
#include <srt.h>

size_t gammity_srt_layout(int what)
{
    switch (what) {
    case 0: return sizeof(SRT_TRACEBSTATS);
    case 1: return offsetof(SRT_TRACEBSTATS, pktRcvDropTotal);
    case 2: return offsetof(SRT_TRACEBSTATS, pktRcvRetrans);
    case 3: return offsetof(SRT_TRACEBSTATS, msRTT);
    case 4: return offsetof(SRT_TRACEBSTATS, mbpsBandwidth);
    case 5: return offsetof(SRT_TRACEBSTATS, pktSentUniqueTotal);
    case 6: return offsetof(SRT_TRACEBSTATS, byteRecvUnique);
    case 7: return sizeof(SRT_EPOLL_EVENT);
    case 8: return (size_t)SRTO_PEERIDLETIMEO;
    case 9: return (size_t)SRTO_STREAMID;
    case 10: return (size_t)SRT_ECONNLOST;
    case 11: return (size_t)SRT_EASYNCRCV;
    case 12: return (size_t)SRT_REJ_BADSECRET;
    case 13: return (size_t)SRTS_NONEXIST;
    case 14: return (size_t)SRT_ENOSERVER;
    case 15: return (size_t)SRTO_MAXBW;
    case 16: return (size_t)SRTO_INPUTBW;
    case 17: return (size_t)SRTO_OHEADBW;
    case 18: return (size_t)SRTO_PACKETFILTER;
    case 19: return sizeof(SRT_SOCKGROUPDATA);
    case 20: return offsetof(SRT_SOCKGROUPDATA, weight);
    case 21: return offsetof(SRT_SOCKGROUPDATA, token);
    case 22: return sizeof(SRT_SOCKGROUPCONFIG);
    case 23: return offsetof(SRT_SOCKGROUPCONFIG, weight);
    case 24: return offsetof(SRT_SOCKGROUPCONFIG, config);
    case 25: return offsetof(SRT_SOCKGROUPCONFIG, token);
    case 26: return (size_t)SRTO_GROUPCONNECT;
    case 27: return (size_t)SRTO_GROUPTYPE;
    case 28: return (size_t)SRT_GTYPE_BACKUP;
    case 29: return (size_t)SRT_GST_BROKEN;
    default: return 0;
    }
}
