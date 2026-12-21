// Prepare local TLS and private directories before the unprivileged provisioner starts.
import { createPrivateKey, randomUUID, X509Certificate } from 'node:crypto';
import { chownSync, chmodSync, readFileSync, renameSync, writeFileSync } from 'node:fs';

const config = '/issuer';
const trust = '/public';
function install(path, value, uid) {
  const staging = path + '.' + randomUUID();
  writeFileSync(staging, value, { flag: 'wx', mode: 0o400, flush: true });
  chownSync(staging, uid, 0);
  renameSync(staging, path);
}

function reusableCertificate(ca) {
  try {
    const cert = new X509Certificate(readFileSync(config + '/server.crt'));
    return (
      !cert.ca &&
      cert.checkHost('login.localhost') === 'login.localhost' &&
      cert.checkPrivateKey(createPrivateKey(readFileSync(config + '/server.key'))) &&
      cert.verify(new X509Certificate(ca).publicKey) &&
      Date.parse(cert.validFrom) <= Date.now() &&
      Date.parse(cert.validTo) > Date.now() + 86400000
    );
  } catch (error) {
    if (error.code !== 'ENOENT') throw error;
    return false;
  }
}

try {
  process.umask(0o077);
  let body = '';
  for await (const part of process.stdin.setEncoding('utf8')) {
    body += part;
    if (body.length > 65536) throw new Error();
  }
  const { ca, cert, key } = JSON.parse(body);
  for (const path of [config, config + '/import', trust]) {
    chmodSync(path, 0o700);
    chownSync(path, 1000, 0);
  }
  if (!reusableCertificate(ca)) {
    install(config + '/server.crt', cert, 1000);
    install(config + '/server.key', key, 1000);
  }
  install(trust + '/ca.pem', ca, 1000);
} catch {
  console.error('Cannot prepare the Console issuer certificates.');
  process.exitCode = 1;
}
