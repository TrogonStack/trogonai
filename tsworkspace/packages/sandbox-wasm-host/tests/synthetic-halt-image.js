export function syntheticHaltImage(offset, uartByte) {
  const image = new Uint8Array(80);
  const header = new DataView(image.buffer);
  header.setUint32(0, 0x14000010, true); // B to the code after the Image header.
  header.setBigUint64(8, offset, true);
  header.setBigUint64(16, BigInt(image.byteLength), true);
  image.set([0x41, 0x52, 0x4d, 0x64], 56);
  // MOVZ X1,#0x900,LSL #16; MOVZ W2,#byte; STRB W2,[X1]; undefined instruction.
  const instructions = [0xd2a12001, 0x52800002 | (uartByte << 5), 0x39000022, 0xffffffff];
  instructions.forEach((op, i) => header.setUint32(64 + i * 4, op, true));
  return image;
}
