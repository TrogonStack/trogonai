const LINUX_SEED_BYTES = 32;
const DARWIN_XNU_SEED_BYTES = 256;

export function bootSeedBytes(entropy) {
  if (entropy === undefined || entropy === 'linux') return LINUX_SEED_BYTES;
  if (entropy === 'darwin-xnu') return LINUX_SEED_BYTES + DARWIN_XNU_SEED_BYTES;
  throw new TypeError('Unknown boot entropy capability');
}

export function fillBootSeed(entropy, randomValues = (bytes) => crypto.getRandomValues(bytes)) {
  const seed = randomValues(new Uint8Array(bootSeedBytes(entropy)));
  if (entropy === 'darwin-xnu' && seed.subarray(LINUX_SEED_BYTES).every((byte) => byte === 0)) {
    seed.fill(0);
    throw new RangeError('Guest boot entropy is unusable');
  }
  return seed;
}
