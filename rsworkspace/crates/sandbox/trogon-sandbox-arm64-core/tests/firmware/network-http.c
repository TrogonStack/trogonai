/* Freestanding single-connection acceptance guest. The peer and payload are
 * fixed. */
#include <stddef.h>
#include <stdint.h>

typedef uint8_t u8;
typedef uint16_t u16;
typedef uint32_t u32;
typedef uint64_t u64;

static const u8 guest_mac[] = {2, 0xdc, 0x72, 0, 0, 1};
static const u8 host_mac[] = {2, 0, 0, 0, 0, 2};
#ifdef NETWORK_DISCOVERY
static u8 guest_ip[4], host_ip[4], gateway_ip[4];
static const char request[] = "GET /fixture HTTP/1.1\r\nHost: "
                              "fixture.test:8080\r\nConnection: close\r\n\r\n";
#else
static const u8 guest_ip[] = {10, 0, 2, 15};
static const u8 host_ip[] = {10, 0, 2, 2};
static const char request[] =
    "GET /fixture HTTP/1.1\r\nHost: 10.0.2.2:8080\r\nConnection: close\r\n\r\n";
#define gateway_ip host_ip
#endif
static const char expected[] = "net-proof-ok";

#define REG(base, offset, t) (*(volatile t *)((uintptr_t)(base) + (offset)))
#define barrier() __asm__ volatile("dmb osh" ::: "memory")
static const uintptr_t pci = 0x4010010000ull;
static const uintptr_t bar = 0x10004000;
struct descriptor {
  u64 address;
  u32 len;
  u16 flags, next;
};
struct used_entry {
  u32 id, len;
};
struct queue {
  struct descriptor descriptors[4];
  volatile u16 flags, avail, ring[4];
  struct {
    volatile u16 flags, idx;
    volatile struct used_entry ring[4];
  } used;
} __attribute__((aligned(16)));

static struct queue rx, tx;
static u8 input[1536] __attribute__((aligned(16)));
static u8 output[1536] __attribute__((aligned(16)));
static volatile u16 *notify_rx, *notify_tx;
static u32 sequence = 1100, acknowledgement;
static size_t matched;
static u16 received;

static void console(const char *s) {
  while (*s)
    REG(0x09000000, 0, u8) = *s++;
}
__attribute__((noreturn)) static void stop(const char *s) {
  console(s);
  for (;;)
    __asm__ volatile("wfi");
}
static void copy(u8 *dst, const u8 *src, size_t len) {
  for (size_t i = 0; i < len; ++i)
    dst[i] = src[i];
}
static void be16(u8 *p, u16 value) {
  p[0] = value >> 8;
  p[1] = value;
}
static void be32(u8 *p, u32 value) {
  be16(p, value >> 16);
  be16(p + 2, value);
}
static u16 read16(const u8 *p) { return (u16)(p[0] << 8 | p[1]); }
static u32 read32(const u8 *p) { return (u32)read16(p) << 16 | read16(p + 2); }
static u32 sum(const u8 *p, size_t len) {
  u32 total = 0;
  for (; len > 1; p += 2, len -= 2)
    total += read16(p);
  return total + (len ? ((u32)*p << 8) : 0);
}
static u16 checksum(u32 total) {
  while (total >> 16)
    total = (total & 65535) + (total >> 16);
  return (u16)~total;
}
static volatile u16 *setup_queue(u16 id, struct queue *q, uintptr_t notify,
                                 u32 multiplier) {
  REG(bar, 22, u16) = id;
  if (REG(bar, 24, u16) < 4)
    stop("queue error\n");
  REG(bar, 24, u16) = 4;
  REG(bar, 32, u64) = (uintptr_t)q->descriptors;
  REG(bar, 40, u64) = (uintptr_t)&q->flags;
  REG(bar, 48, u64) = (uintptr_t)&q->used;
  REG(bar, 28, u16) = 1;
  return (volatile u16 *)(notify + REG(bar, 30, u16) * multiplier);
}
static void offer_receive(void) {
  rx.descriptors[0].address = (uintptr_t)input;
  rx.descriptors[0].len = sizeof(input);
  rx.descriptors[0].flags = 2;
  rx.ring[rx.avail % 4] = 0;
  barrier();
  rx.avail++;
  barrier();
  *notify_rx = 0;
}
static void send(size_t size) {
  tx.descriptors[0].address = (uintptr_t)output;
  tx.descriptors[0].len = 12 + size;
  tx.ring[tx.avail % 4] = 0;
  barrier();
  tx.avail++;
  barrier();
  *notify_tx = 1;
  while (tx.used.idx != tx.avail)
    barrier();
}
static void ethernet(u16 type) {
  copy(output + 12, host_mac, 6);
  copy(output + 18, guest_mac, 6);
  be16(output + 24, type);
}
static void arp(void) {
  ethernet(0x0806);
  u8 *a = output + 26;
  be16(a, 1);
  be16(a + 2, 0x0800);
  a[4] = 6;
  a[5] = 4;
  be16(a + 6, 1);
  copy(a + 8, guest_mac, 6);
  copy(a + 14, guest_ip, 4);
  for (unsigned i = 0; i < 6; i++)
    a[18 + i] = 0;
  copy(a + 24, gateway_ip, 4);
  send(42);
}
static void tcp(u8 flags, const char *data, size_t len) {
  ethernet(0x0800);
  u8 *ip = output + 26, *t = ip + 20;
  for (unsigned i = 0; i < 40; i++)
    ip[i] = 0;
  ip[0] = 0x45;
  be16(ip + 2, 40 + len);
  ip[8] = 64;
  ip[9] = 6;
  copy(ip + 12, guest_ip, 4);
  copy(ip + 16, host_ip, 4);
  be16(ip + 10, checksum(sum(ip, 20)));
  be16(t, 43434);
  be16(t + 2, 8080);
  be32(t + 4, sequence);
  be32(t + 8, acknowledgement);
  t[12] = 0x50;
  t[13] = flags;
  be16(t + 14, 8192);
  copy(t + 20, (const u8 *)data, len);
  be16(t + 16, checksum(sum(ip + 12, 8) + 6 + 20 + len + sum(t, 20 + len)));
  sequence += len + ((flags & 2) != 0) + ((flags & 1) != 0);
  send(54 + len);
}
#ifdef NETWORK_DISCOVERY
#include "network-discovery.h"
#endif

void start(void) {
  if (REG(pci, 0, u32) != 0x10411af4)
    stop("no nic\n");
  REG(pci, 16, u32) = bar;
  REG(pci, 4, u16) = 6;
  uintptr_t notify = 0;
  u32 multiplier = 0;
  for (u8 cap = REG(pci, 0x34, u8); cap; cap = REG(pci, cap + 1, u8)) {
    if (REG(pci, cap + 3, u8) == 2) {
      notify = bar + REG(pci, cap + 8, u32);
      multiplier = REG(pci, cap + 16, u32);
    }
  }
  if (!notify)
    stop("no notify\n");
  REG(bar, 20, u8) = 0;
  REG(bar, 20, u8) = 3;
  REG(bar, 8, u32) = 1;
  REG(bar, 12, u32) = 1;
  REG(bar, 8, u32) = 0;
  REG(bar, 12, u32) = 0x10020;
  REG(bar, 20, u8) = 11;
  if (REG(bar, 20, u8) != 11)
    stop("features failed\n");
  notify_rx = setup_queue(0, &rx, notify, multiplier);
  notify_tx = setup_queue(1, &tx, notify, multiplier);
  REG(bar, 20, u8) = 15;
  offer_receive();
#ifdef NETWORK_DISCOVERY
  discover_peer();
#endif
  arp();
  int established = 0, syn_sent = 0;
  for (;;) {
    while (rx.used.idx == received)
      barrier();
    barrier();
    const u32 length = rx.used.ring[received % 4].len;
    received++;
    const u8 *frame = input + 12;
    if (length >= 54 && read16(frame + 12) == 0x0806 &&
        read16(frame + 20) == 2 && !syn_sent) {
      syn_sent = 1;
      tcp(2, 0, 0);
    } else if (length >= 66 && read16(frame + 12) == 0x0800 && frame[23] == 6) {
      const u8 *ip = frame + 14, *t = ip + (ip[0] & 15) * 4;
      const size_t header = (ip[0] & 15) * 4 + (t[12] >> 4) * 4;
      const size_t total = read16(ip + 2);
      if (total < header || total + 26 > length || read16(t) != 8080 ||
          read16(t + 2) != 43434)
        stop("bad peer\n");
      if (t[13] & 4)
        stop("relay refused\n");
      if ((t[13] & 18) == 18 && !established && read32(t + 8) == sequence) {
        acknowledgement = read32(t + 4) + 1;
        established = 1;
        tcp(16, 0, 0);
        tcp(24, request, sizeof(request) - 1);
      } else if (established && read32(t + 4) == acknowledgement &&
                 (total > header || (t[13] & 1))) {
        const u8 *data = ip + header;
        for (size_t i = 0; i < total - header && matched < sizeof(expected) - 1;
             i++) {
          if (data[i] == expected[matched])
            matched++;
          else
            matched = (data[i] == expected[0]);
        }
        acknowledgement += total - header + ((t[13] & 1) != 0);
        tcp(matched == sizeof(expected) - 1 ? 17 : 16, 0, 0);
#ifdef NETWORK_CHECKPOINT_TEST
        if (matched && matched < sizeof(expected) - 1)
          stop("HTTP response pending\n");
#endif
        if (matched == sizeof(expected) - 1)
          stop("HTTP guest received net-proof-ok\n");
        if (t[13] & 1)
          stop("missing response\n");
      }
    }
    offer_receive();
  }
}
