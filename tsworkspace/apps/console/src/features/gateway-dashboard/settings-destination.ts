export function consoleOrigin(value: string): string | undefined {
  if (!URL.canParse(value)) return;
  const url = new URL(value);
  if (url.protocol !== 'https:' || (value !== url.origin && value !== url.origin + '/')) return;
  return url.origin;
}

export function settingsLink(personal: boolean, origin = import.meta.env.VITE_PROVIDER_CONSOLE_ORIGIN) {
  const path = personal ? '/provider-settings?view=personal' : '/provider-settings';
  return (origin ? (consoleOrigin(origin) ?? '') : '') + path;
}
