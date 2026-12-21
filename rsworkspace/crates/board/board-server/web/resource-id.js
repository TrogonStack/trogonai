export function ulid() {
  const alphabet = "0123456789abcdefghjkmnpqrstvwxyz";
  let entropy = 0n;
  for (const byte of crypto.getRandomValues(new Uint8Array(10))) {
    entropy = (entropy << 8n) | BigInt(byte);
  }
  let value = (BigInt(Date.now()) << 80n) | entropy;
  let encoded = "";
  for (let index = 0; index < 26; index += 1) {
    encoded = alphabet[Number(value & 31n)] + encoded;
    value >>= 5n;
  }
  return encoded;
}
