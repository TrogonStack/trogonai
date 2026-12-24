/* Compile network-http.c with -DNETWORK_DISCOVERY for
 * SANDBOX_ARM64_DISCOVERY_FIRMWARE. */
static const u8 broadcast_ip[] = {255, 255, 255, 255};
static const u8 unassigned_ip[4];
static const u8 broadcast_mac[] = {255, 255, 255, 255, 255, 255};
static u8 dns_ip[4];
static const u32 xid = 0x5382f629;

static void send_udp(u16 src, u16 dest, const u8 *from, const u8 *to,
                     size_t bytes) {
  ethernet(0x0800);
  if (to == broadcast_ip)
    copy(output + 12, broadcast_mac, 6);
  u8 *ip = output + 26, *udp = ip + 20;
  for (unsigned i = 0; i < 28; i++)
    ip[i] = 0;
  ip[0] = 0x45;
  ip[8] = 64;
  ip[9] = 17;
  be16(ip + 2, 28 + bytes);
  copy(ip + 12, from, 4);
  copy(ip + 16, to, 4);
  be16(ip + 10, checksum(sum(ip, 20)));
  be16(udp, src);
  be16(udp + 2, dest);
  be16(udp + 4, 8 + bytes);
  send(42 + bytes);
}

static const u8 *receive_udp(u16 source, u16 destination, size_t *bytes) {
  for (;;) {
    while (rx.used.idx == received)
      barrier();
    barrier();
    u32 size = rx.used.ring[received++ % 4].len;
    const u8 *ip = input + 26;
    if (size >= 54 && read16(input + 24) == 0x800 && ip[0] == 0x45 &&
        ip[9] == 17 && read16(ip + 20) == source &&
        read16(ip + 22) == destination) {
      u16 udp_len = read16(ip + 24);
      if (udp_len < 8 || udp_len > size - 46)
        stop("invalid UDP length\n");
      *bytes = udp_len - 8;
      return ip + 28;
    }
    offer_receive();
  }
}

static void dhcp_send(u8 kind) {
  u8 *p = output + 54;
  for (size_t i = 0; i < 300; i++)
    p[i] = 0;
  p[0] = p[1] = 1;
  p[2] = 6;
  be32(p + 4, xid);
  be16(p + 10, 0x8000);
  copy(p + 28, guest_mac, 6);
  be32(p + 236, 0x63825363);
  u8 *o = p + 240;
  *o++ = 53;
  *o++ = 1;
  *o++ = kind;
  if (kind == 3) {
    *o++ = 50;
    *o++ = 4;
    copy(o, guest_ip, 4);
    o += 4;
    *o++ = 54;
    *o++ = 4;
    copy(o, gateway_ip, 4);
    o += 4;
  }
  *o = 255;
  send_udp(68, 67, unassigned_ip, broadcast_ip, 300);
}

static void dhcp_reply(u8 kind) {
  size_t len;
  const u8 *p = receive_udp(67, 68, &len);
  if (len < 241 || p[0] != 2 || read32(p + 4) != xid ||
      read32(p + 236) != 0x63825363)
    stop("invalid DHCP reply\n");
  u8 type = 0;
  u32 router = 0, server = 0, dns = 0;
  for (size_t i = 240; i < len;) {
    u8 tag = p[i++];
    if (tag == 255)
      break;
    if (tag == 0)
      continue;
    if (i == len)
      stop("invalid DHCP option\n");
    u8 n = p[i++];
    if (n > len - i)
      stop("invalid DHCP option\n");
    if (tag == 53 && n == 1)
      type = p[i];
    if (tag == 54 && n == 4)
      server = read32(p + i);
    if (tag == 3 && n == 4)
      router = read32(p + i);
    if (tag == 6 && n == 4)
      dns = read32(p + i);
    i += n;
  }
  if (type != kind || read32(p + 16) != 0x0a00020f || server != 0x0a000202 ||
      router != server || dns != 0x0a000203)
    stop("unexpected DHCP lease\n");
  copy(guest_ip, p + 16, 4);
  be32(gateway_ip, router);
  be32(dns_ip, dns);
  offer_receive();
}

static void discover_peer(void) {
  dhcp_send(1);
  dhcp_reply(2);
  dhcp_send(3);
  dhcp_reply(5);
  console("DHCP ACK 10.0.2.15 gateway 10.0.2.2 DNS 10.0.2.3\n");

  static const u8 query[] = {0x1a, 0x79, 1,   0,   0,   1,   0,   0,   0,   0,
                             0,    0,    7,   'f', 'i', 'x', 't', 'u', 'r', 'e',
                             4,    't',  'e', 's', 't', 0,   0,   1,   0,   1};
  copy(output + 54, query, sizeof(query));
  send_udp(52000, 53, guest_ip, dns_ip, sizeof(query));
  size_t len;
  const u8 *answer = receive_udp(53, 52000, &len);
  if (read32(input + 38) != read32(dns_ip) ||
      read32(input + 42) != read32(guest_ip) || len != sizeof(query) + 16 ||
      read16(answer) != read16(query) ||
      (read16(answer + 2) & 0x800f) != 0x8000 || read16(answer + 6) != 1)
    stop("invalid DNS answer\n");
  for (size_t i = 12; i < sizeof(query); i++)
    if (answer[i] != query[i])
      stop("unexpected DNS question\n");
  const u8 *rr = answer + sizeof(query);
  if (read16(rr) != 0xc00c || read16(rr + 2) != 1 || read16(rr + 4) != 1 ||
      read16(rr + 10) != 4 || read32(rr + 12) != 0xc6120001)
    stop("unexpected DNS address\n");
  copy(host_ip, rr + 12, 4);
  console("DNS fixture.test 198.18.0.1\n");
  offer_receive();
}
