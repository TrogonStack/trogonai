import { CloudIcon, FlaskConicalIcon, LayersIcon, RouteIcon, ServerIcon } from 'lucide-react';
import type { CSSProperties, ReactNode } from 'react';

import { cn } from '@/lib/utils';

interface Appearance {
  readonly hue: number;
  readonly icon?: ReactNode;
  readonly monogram?: string;
}

const known: Readonly<Record<string, Appearance>> = {
  openai: { hue: 162, monogram: 'O' },
  anthropic: {
    hue: 45,
    icon: (
      <ProviderMark path="M17.3041 3.541h-3.6718l6.696 16.918H24Zm-10.6082 0L0 20.459h3.7442l1.3693-3.5527h7.0052l1.3693 3.5528h3.7442L10.5363 3.5409Zm-.3712 10.2232 2.2914-5.9456 2.2914 5.9456Z" />
    ),
  },
  'google-gemini': { hue: 255, icon: <GeminiMark /> },
  'google-vertex': { hue: 255, icon: <GeminiMark /> },
  bedrock: { hue: 70, icon: <LayersIcon /> },
  'aws-bedrock': { hue: 70, icon: <LayersIcon /> },
  crusoe: { hue: 30, monogram: 'C' },
  mistral: {
    hue: 30,
    icon: (
      <ProviderMark path="M17.143 3.429v3.428h-3.429v3.429h-3.428V6.857H6.857V3.43H3.43v13.714H0v3.428h10.286v-3.428H6.857v-3.429h3.429v3.429h3.429v-3.429h3.428v3.429h-3.428v3.428H24v-3.428h-3.43V3.429z" />
    ),
  },
  openrouter: { hue: 215, icon: <RouteIcon /> },
  'test-harness': { hue: 170, icon: <FlaskConicalIcon /> },
  'vercel-ai-gateway': { hue: 220, icon: <ProviderMark path="m12 1.608 12 20.784H0Z" /> },
  'cloudflare-ai-gateway': { hue: 50, icon: <CloudIcon /> },
  ollama: { hue: 300, icon: <ServerIcon /> },
  'ollama-cloud': { hue: 300, icon: <ServerIcon /> },
};

function ProviderMark({ path }: { path: string }) {
  return (
    <svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
      <path d={path} />
    </svg>
  );
}

function GeminiMark() {
  return (
    <ProviderMark path="M11.04 19.32Q12 21.51 12 24q0-2.49.93-4.68.96-2.19 2.58-3.81t3.81-2.55Q21.51 12 24 12q-2.49 0-4.68-.93a12.3 12.3 0 0 1-3.81-2.58 12.3 12.3 0 0 1-2.58-3.81Q12 2.49 12 0q0 2.49-.96 4.68-.93 2.19-2.55 3.81a12.3 12.3 0 0 1-3.81 2.58Q2.49 12 0 12q2.49 0 4.68.96 2.19.93 3.81 2.55t2.55 3.81" />
  );
}

function hashHue(value: string): number {
  let hash = 0;
  for (const character of value) hash = (hash * 31 + character.codePointAt(0)!) % 360;
  return hash;
}

function appearance(providerId: string, name: string | undefined): Appearance {
  const match = known[providerId];
  if (match) return match;
  const source = (name || providerId).trim();
  return { hue: hashHue(providerId), monogram: (source[0] ?? '?').toUpperCase() };
}

const sizes = {
  sm: 'size-6 rounded-[5px] text-[11px] [&_svg]:size-3.5',
  md: 'size-8 rounded-md text-[13px] [&_svg]:size-4',
  lg: 'size-12 rounded-lg text-xl [&_svg]:size-6',
} as const;

interface ProviderAvatarProps {
  providerId: string;
  name?: string;
  size?: keyof typeof sizes;
  muted?: boolean;
  className?: string;
}

export function ProviderAvatar({ providerId, name, size = 'md', muted, className }: ProviderAvatarProps) {
  const { hue, icon, monogram } = appearance(providerId, name);
  return (
    <span
      aria-hidden="true"
      style={{ '--avatar-hue': hue } as CSSProperties}
      className={cn(
        'avatar-tint inline-flex shrink-0 items-center justify-center font-mono font-bold select-none',
        sizes[size],
        muted && 'opacity-50 grayscale',
        className,
      )}
    >
      {icon ?? monogram}
    </span>
  );
}
