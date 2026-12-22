// Only plain web links are ever rendered as anchors: no other scheme and no embedded credentials.
export function webLink(value: string): URL | undefined {
  if (!URL.canParse(value)) return undefined;
  const url = new URL(value);
  return ['http:', 'https:'].includes(url.protocol) && !url.username && !url.password ? url : undefined;
}
