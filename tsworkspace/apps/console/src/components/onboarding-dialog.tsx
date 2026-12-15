import { Link } from '@tanstack/react-router';
import {
  ArrowRightIcon,
  ArrowUpRightIcon,
  BirdIcon,
  BotIcon,
  CalendarClockIcon,
  CheckIcon,
  ChevronLeftIcon,
  CircleGaugeIcon,
  CloudCogIcon,
  CodeXmlIcon,
  CopyIcon,
  ExternalLinkIcon,
  FolderKanbanIcon,
  GithubIcon,
  KeyRoundIcon,
  KeySquareIcon,
  Layers3Icon,
  NetworkIcon,
  PlugZapIcon,
  ShieldCheckIcon,
  SlidersHorizontalIcon,
  SparklesIcon,
  WebhookIcon,
  XIcon,
} from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import { useState, type ReactNode } from 'react';

import { NativeClaudeCode } from '@/components/native-claude-code';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog';
import { Segmented } from '@/components/ui/segmented';
import { cn } from '@/lib/utils';

const onboardingStorageKey = 'trogonai-console-onboarding-complete';

interface OnboardingStep {
  readonly title: string;
  readonly icon: LucideIcon;
}

const steps: readonly OnboardingStep[] = [
  { title: 'Welcome', icon: SparklesIcon },
  { title: 'Connect access', icon: PlugZapIcon },
  { title: 'Create a workspace', icon: FolderKanbanIcon },
  { title: 'Run it your way', icon: SlidersHorizontalIcon },
];

interface FeatureCardProps {
  readonly icon: LucideIcon;
  readonly tone: 'lime' | 'blue' | 'violet';
  readonly title: string;
  readonly description: string;
  readonly items: readonly string[];
}

function FeatureCard({ icon: Icon, tone, title, description, items }: FeatureCardProps) {
  return (
    <article className="group border-border/80 bg-background/35 hover:border-border hover:bg-background/60 flex min-h-52 flex-col gap-4 rounded-xl border p-4 transition-colors">
      <div
        className={cn(
          'flex size-10 items-center justify-center rounded-lg border',
          tone === 'lime' && 'border-primary/20 bg-primary/12 text-primary-ink',
          tone === 'blue' && 'border-info/20 bg-info-soft text-info',
          tone === 'violet' && 'border-chart-4/20 bg-chart-4/12 text-chart-4',
        )}
      >
        <Icon className="size-5" aria-hidden="true" />
      </div>
      <div className="flex flex-1 flex-col gap-2">
        <h3 className="text-foreground text-sm font-semibold tracking-tight">{title}</h3>
        <p className="text-muted-foreground text-[13px] leading-5">{description}</p>
      </div>
      <ul className="text-muted-foreground flex flex-col gap-1.5 text-[12px]">
        {items.map((item) => (
          <li key={item} className="flex items-center gap-2">
            <CheckIcon className="text-primary-ink size-3.5 shrink-0" aria-hidden="true" />
            <span>{item}</span>
          </li>
        ))}
      </ul>
    </article>
  );
}

function WelcomeStep() {
  return (
    <div className="flex flex-col gap-7">
      <div className="flex flex-col gap-2">
        <p className="micro text-primary-ink">A calmer control plane for your AI stack</p>
        <h2 className="text-foreground max-w-2xl text-2xl font-semibold tracking-[-0.03em] sm:text-[28px]">
          Welcome to TrogonAI Console
        </h2>
        <p className="text-muted-foreground max-w-2xl text-[15px] leading-6">
          Connect the services you trust, keep access explicit, and give every workload a clear path from request to
          response.
        </p>
      </div>
      <div className="grid gap-3 lg:grid-cols-3">
        <FeatureCard
          icon={NetworkIcon}
          tone="blue"
          title="See the whole graph"
          description="Keep workspaces, projects, and environments close to the work they support."
          items={['Shared project context', 'Clear environment boundaries', 'Fast navigation']}
        />
        <FeatureCard
          icon={ShieldCheckIcon}
          tone="lime"
          title="Stay in control"
          description="Make each connection and secret binding visible, deliberate, and easy to audit."
          items={['Explicit credentials', 'Scoped access', 'Action history']}
        />
        <FeatureCard
          icon={Layers3Icon}
          tone="violet"
          title="Build your path"
          description="Start with one route, then extend the console around the way your team works."
          items={['Provider flexibility', 'Gateway sources', 'Composable workflows']}
        />
      </div>
    </div>
  );
}

interface ProviderMarkProps {
  readonly icon: LucideIcon;
  readonly logo?: string;
}

function ProviderMark({ icon: Icon, logo }: ProviderMarkProps) {
  return logo ? (
    <img
      src={logo}
      alt=""
      aria-hidden="true"
      className={cn(
        'size-5 object-contain',
        (logo === '/providers/anthropic.svg' ||
          logo === '/providers/googlegemini.svg' ||
          logo === '/providers/vercel.svg' ||
          logo === '/providers/claudecode.svg' ||
          logo === '/providers/opencode.svg' ||
          logo === '/providers/githubcopilot.svg' ||
          logo === '/providers/grok.svg' ||
          logo === '/providers/pi.svg' ||
          logo === '/providers/kilocode.svg' ||
          logo === '/providers/hermes.svg') &&
          'dark:invert',
      )}
    />
  ) : (
    <Icon className="size-5" aria-hidden="true" />
  );
}

function ConnectStep() {
  const [selectedProvider, setSelectedProvider] = useState(0);
  const [providerKeys, setProviderKeys] = useState<Record<string, string>>({});
  const [configuredProvider, setConfiguredProvider] = useState<string | null>(null);
  const includedProviders = [
    {
      icon: BirdIcon,
      name: 'TrogonAI',
      label: 'Included access',
      description: 'Start with the included TrogonAI connection.',
    },
    {
      icon: CloudCogIcon,
      logo: '/providers/openai.svg',
      name: 'OpenAI',
      label: 'Subscription',
      description: 'Use your existing ChatGPT subscription.',
    },
  ];
  const optionalProviders = [
    { icon: ShieldCheckIcon, logo: '/providers/anthropic.svg', name: 'Anthropic', placeholder: 'sk-ant-...' },
    { icon: CloudCogIcon, logo: '/providers/openai.svg', name: 'OpenAI', placeholder: 'sk-proj-...' },
    { icon: SparklesIcon, logo: '/providers/googlegemini.svg', name: 'Google AI Studio', placeholder: 'AIza...' },
    { icon: PlugZapIcon, logo: '/providers/openrouter.svg', name: 'OpenRouter', placeholder: 'sk-or-v1-...' },
    { icon: NetworkIcon, logo: '/providers/vercel.svg', name: 'Vercel AI Gateway', placeholder: 'vck_...' },
  ];

  return (
    <div className="flex flex-col gap-7">
      <div className="flex flex-col gap-2">
        <p className="micro text-primary-ink">Step 2 · model access</p>
        <h2 className="text-foreground text-2xl font-semibold tracking-[-0.03em] sm:text-[28px]">
          Pick your model provider
        </h2>
        <p className="text-muted-foreground max-w-2xl text-[15px] leading-6">
          Start with an included connection, or add a key to bring your own model access.
        </p>
      </div>
      <div className="border-border/80 bg-background/25 overflow-hidden rounded-xl border">
        <div className="divide-border/70 divide-y">
          {includedProviders.map(({ icon: Icon, logo, name, label, description }, index) => (
            <button
              key={name}
              type="button"
              aria-pressed={selectedProvider === index}
              onClick={() => setSelectedProvider(index)}
              className={cn(
                'group flex w-full cursor-pointer items-center gap-4 px-4 py-3.5 text-left transition-colors focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/70 focus-visible:outline-none sm:px-5',
                selectedProvider === index ? 'bg-primary/7' : 'hover:bg-background/55',
              )}
            >
              <span className="border-border bg-muted/70 text-primary-ink flex size-10 shrink-0 items-center justify-center rounded-lg border">
                <ProviderMark icon={Icon} logo={logo} />
              </span>
              <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                <span className="text-foreground text-sm font-semibold">{name}</span>
                <span className="text-muted-foreground text-[12px] leading-5">{label}</span>
              </span>
              <span className="text-muted-foreground hidden min-w-0 flex-1 text-[13px] lg:block">{description}</span>
              <span className="text-success-ink flex shrink-0 items-center gap-1.5 text-[12px] font-medium">
                <CheckIcon className="size-3.5" aria-hidden="true" /> Ready
              </span>
            </button>
          ))}
        </div>
      </div>
      <NativeClaudeCode />
      <div className="flex flex-col gap-3">
        <div className="text-muted-foreground flex items-center gap-3 text-[12px]">
          <span className="bg-border/70 h-px flex-1" />
          <span>Optional</span>
          <span className="bg-border/70 h-px flex-1" />
        </div>
        <div className="border-border/80 bg-background/25 overflow-hidden rounded-xl border">
          <div className="divide-border/70 divide-y">
            {optionalProviders.map(({ icon: Icon, logo, name, placeholder }) => {
              const value = providerKeys[name] ?? '';
              const isConfigured = configuredProvider === name;
              return (
                <div key={name} className="flex flex-col gap-3 px-4 py-3 sm:flex-row sm:items-center sm:px-5">
                  <div className="flex min-w-44 items-center gap-3">
                    <span className="border-border bg-muted/70 text-muted-foreground flex size-10 shrink-0 items-center justify-center rounded-lg border">
                      <ProviderMark icon={Icon} logo={logo} />
                    </span>
                    <span className="flex min-w-0 flex-col gap-0.5">
                      <span className="text-foreground text-sm font-semibold">{name}</span>
                      <a
                        href="#provider-key"
                        className="text-muted-foreground hover:text-foreground inline-flex cursor-pointer items-center gap-1 text-[12px]"
                      >
                        Get a key <ExternalLinkIcon className="size-3" aria-hidden="true" />
                      </a>
                    </span>
                  </div>
                  <input
                    id={`${name.toLowerCase().replaceAll(' ', '-')}-key`}
                    value={value}
                    onChange={(event) => setProviderKeys((current) => ({ ...current, [name]: event.target.value }))}
                    placeholder={placeholder}
                    aria-label={`${name} API key`}
                    className="border-input bg-muted/30 text-foreground placeholder:text-muted-foreground/70 focus-visible:ring-ring/70 h-10 min-w-0 flex-1 rounded-md border px-3 text-sm outline-none focus-visible:ring-2"
                  />
                  <Button
                    type="button"
                    variant="outline"
                    size="default"
                    disabled={!value.trim() || isConfigured}
                    onClick={() => setConfiguredProvider(name)}
                    className="w-full sm:w-auto"
                  >
                    {isConfigured ? 'Added' : 'Set up'}
                  </Button>
                </div>
              );
            })}
          </div>
        </div>
      </div>
      <div className="border-border/70 bg-muted/35 text-muted-foreground flex items-center gap-3 rounded-lg border px-3.5 py-3 text-[12px]">
        <KeyRoundIcon className="text-primary-ink size-4 shrink-0" aria-hidden="true" />
        <span>Keys are stored through the existing secret-management flow.</span>
      </div>
    </div>
  );
}

interface AgentOption {
  readonly icon: LucideIcon;
  readonly logo?: string;
  readonly name: string;
}

interface AgentSetup {
  readonly configFile: string;
  readonly configPath: string;
  readonly connectInstruction: string;
  readonly copilotMcpConfig?: boolean;
  readonly docs?: readonly { label: string; href: string }[];
  readonly gatewayConfig?: boolean;
  readonly mcpConfig?: boolean;
  readonly runCommand: string;
  readonly testPrompt: string;
}

const agentSetups: Readonly<Record<string, AgentSetup>> = {
  Codex: {
    configFile: 'config.toml',
    configPath: '~/.codex/config.toml',
    connectInstruction: 'Use the TrogonAI provider block above for Codex subscription or API-key access.',
    docs: [
      { label: 'Codex config docs', href: 'https://learn.chatgpt.com/docs/config-file/config-reference' },
      { label: 'Codex authentication docs', href: 'https://learn.chatgpt.com/docs/auth' },
    ],
    runCommand: 'codex',
    testPrompt: 'Hi TrogonAI',
  },
  OpenCode: {
    configFile: 'opencode.json',
    configPath: '~/.config/opencode/opencode.json (or a project opencode.json)',
    connectInstruction: 'Use the TrogonAI model and enabled provider entries from this config.',
    docs: [
      { label: 'OpenCode config docs', href: 'https://opencode.ai/docs/config/' },
      { label: 'OpenCode providers docs', href: 'https://opencode.ai/docs/providers/' },
    ],
    runCommand: 'opencode',
    testPrompt: 'Hi TrogonAI',
  },
  'Kilo Code': {
    configFile: 'kilo.jsonc',
    configPath: '~/.config/kilo/kilo.jsonc (or a project kilo.jsonc)',
    connectInstruction: 'Reopen Kilo Code and pick one of the TrogonAI models.',
    docs: [
      { label: 'Kilo Code custom models docs', href: 'https://kilo.ai/docs/code-with-ai/agents/custom-models' },
      { label: 'Kilo Code provider docs', href: 'https://kilo.ai/docs/ai-providers' },
    ],
    runCommand: 'kilo',
    testPrompt: 'Hi TrogonAI',
  },
  Hermes: {
    configFile: 'config.yaml',
    configPath: '~/.hermes/config.yaml',
    connectInstruction:
      'Hermes starts on the TrogonAI Claude provider and includes the TrogonAI MCP server. Use /model in a session to switch providers.',
    docs: [
      { label: 'Hermes provider docs', href: 'https://hermes-agent.nousresearch.com/docs/integrations/providers' },
      {
        label: 'Hermes configuration docs',
        href: 'https://hermes-agent.nousresearch.com/docs/user-guide/configuration',
      },
    ],
    runCommand: 'hermes',
    testPrompt: 'Hi TrogonAI',
  },
  Pi: {
    configFile: 'models.json',
    configPath: '~/.pi/agent/models.json',
    connectInstruction: 'Add the TrogonAI MCP server to .mcp.json so Pi can use TrogonAI tools and connectors.',
    docs: [
      { label: 'Pi models configuration docs', href: 'https://docs.pi.dev/latest/models-configuration' },
      { label: 'Pi MCP docs', href: 'https://docs.pi.dev/latest/mcp' },
    ],
    mcpConfig: true,
    runCommand: 'pi',
    testPrompt: 'Hi TrogonAI',
  },
  'GitHub Copilot': {
    configFile: 'your shell profile',
    configPath: '~/.zshrc or ~/.bashrc',
    connectInstruction:
      'Add this to ~/.copilot/mcp-config.json to let GitHub Copilot use TrogonAI tools and connectors over MCP. No authentication is required.',
    copilotMcpConfig: true,
    docs: [
      {
        label: 'GitHub Copilot CLI provider docs',
        href: 'https://docs.github.com/en/copilot/concepts/copilot-surfaces/copilot-cli',
      },
      {
        label: 'GitHub Copilot CLI MCP docs',
        href: 'https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-mcp-servers',
      },
    ],
    runCommand: 'copilot',
    testPrompt: 'Hi TrogonAI',
  },
  Grok: {
    configFile: 'config.toml',
    configPath: '~/.grok/config.toml',
    connectInstruction: 'Use the TrogonAI DeepSeek provider block from this config.',
    runCommand: 'grok',
    testPrompt: 'Hi TrogonAI',
  },
  Other: {
    configFile: 'agent settings',
    configPath: 'your agent settings',
    connectInstruction: 'Point your agent at the TrogonAI LLM and MCP endpoints. No authentication is required.',
    gatewayConfig: true,
    runCommand: 'your-agent',
    testPrompt: 'Hi TrogonAI',
  },
};

function CopyCode({ label, code }: { label: string; code: string }) {
  const [copied, setCopied] = useState(false);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(code);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1400);
    } catch {
      setCopied(false);
    }
  };

  return (
    <div className="border-border/80 bg-background/35 overflow-hidden rounded-lg border">
      <div className="border-border/70 text-muted-foreground flex items-center justify-between border-b px-3.5 py-2 text-[12px]">
        <span className="font-mono">{label}</span>
        <Button type="button" variant="ghost" size="sm" onClick={copy} className="h-6 px-2 text-[11px]">
          <CopyIcon /> {copied ? 'Copied' : 'Copy'}
        </Button>
      </div>
      <pre className="text-foreground overflow-x-auto px-3.5 py-3 font-mono text-[12px] leading-5">{code}</pre>
    </div>
  );
}

function WorkspaceStep() {
  const [selectedAgent, setSelectedAgent] = useState('Codex');
  const [copilotProvider, setCopilotProvider] = useState<'anthropic' | 'openai'>('anthropic');
  const agents: readonly AgentOption[] = [
    { icon: SparklesIcon, logo: '/providers/claudecode.svg', name: 'Claude Code' },
    { icon: CloudCogIcon, logo: '/providers/openai.svg', name: 'Codex' },
    { icon: CodeXmlIcon, logo: '/providers/opencode.svg', name: 'OpenCode' },
    { icon: CircleGaugeIcon, logo: '/providers/kilocode.svg', name: 'Kilo Code' },
    { icon: SparklesIcon, logo: '/providers/hermes.svg', name: 'Hermes' },
    { icon: NetworkIcon, logo: '/providers/pi.svg', name: 'Pi' },
    { icon: GithubIcon, logo: '/providers/githubcopilot.svg', name: 'GitHub Copilot' },
    { icon: XIcon, logo: '/providers/grok.svg', name: 'Grok' },
    { icon: BotIcon, name: 'Other' },
  ];
  const isCopilot = selectedAgent === 'GitHub Copilot';
  const baseUrl = 'https://your-console-host';
  const config = `{
  "env": {
    "TROGONAI_BASE_URL": "${baseUrl}"
  }
}`;
  const agentConfig =
    selectedAgent === 'Codex'
      ? `# Keep model_provider above the first [table] in ~/.codex/config.toml, or Codex ignores it
model_provider = "trogonai"

[model_providers.trogonai]
name = "TrogonAI"
base_url = "${baseUrl}/codex"
requires_openai_auth = true`
      : selectedAgent === 'OpenCode'
        ? `{
  "$schema": "https://opencode.ai/config.json",
  "model": "trogonai-anthropic/claude-fable-5",
  "enabled_providers": [
    "trogonai-anthropic",
    "trogonai-openai"
  ]
}`
        : selectedAgent === 'Kilo Code'
          ? `{
  "$schema": "https://app.kilo.ai/config.json",
  "model": "trogonai-anthropic/claude-fable-5",
  "enabled_providers": [
    "trogonai-anthropic",
    "trogonai-openai"
  ]
}`
          : selectedAgent === 'Pi'
            ? `{
  "$schema": "https://pi.dev/schemas/models.schema.json",
  "providers": {
    "trogonai-anthropic": {
      "baseUrl": "${baseUrl}",
      "api": "anthropic-messages",
      "apiKey": "no-key-required",
      "models": [
        { "id": "claude-fable-5" },
        { "id": "claude-sonnet-5" }
      ]
    },
    "trogonai-openai": {
      "baseUrl": "${baseUrl}/v1",
      "api": "openai-responses",
      "apiKey": "no-key-required",
      "models": [
        { "id": "deepseek/deepseek-v4.1-flash" },
        { "id": "openai/gpt-5.6-luna" }
      ]
    }
  }
}`
            : selectedAgent === 'Grok'
              ? `[model."deepseek/deepseek-v4.1-flash"]
model = "deepseek/deepseek-v4.1-flash"
base_url = "${baseUrl}/v1"
name = "deepseek/deepseek-v4.1-flash (TrogonAI)"
api_key = "not-required"
api_backend = "chat_completions"`
              : selectedAgent === 'Hermes'
                ? `model:
  default: "claude-fable-5"
  provider: "custom:trogonai-claude"

providers:
  trogonai-claude:
    api: "${baseUrl}/v1"
    transport: "anthropic_messages"
    api_key: "no-key-required"
    default_model: "claude-fable-5"
    models:
      - "claude-fable-5"
      - "claude-haiku-4-5-20251001"
      - "claude-haiku-4-5"
      - "claude-opus-4-7"
      - "claude-opus-4-8"
      - "claude-opus-5"
      - "claude-sonnet-4-6"
      - "claude-sonnet-5"
      - "deepseek/deepseek-v4.1-flash"
      - "openai/gpt-5.6-luna"

  trogonai-responses:
    api: "${baseUrl}/v1"
    transport: "codex_responses"
    api_key: "no-key-required"
    default_model: "deepseek/deepseek-v4.1-flash"
    models:
      - "deepseek/deepseek-v4.1-flash"
      - "openai/gpt-5.6-luna"

  trogonai-completions:
    api: "${baseUrl}/v1"
    transport: "chat_completions"
    api_key: "no-key-required"
    default_model: "deepseek/deepseek-v4.1-flash"
    models:
      - "deepseek/deepseek-v4.1-flash"
      - "openai/gpt-5.6-luna"

mcp_servers:
  trogonai:
    url: "${baseUrl}/v1/mcp"`
                : isCopilot
                  ? copilotProvider === 'anthropic'
                    ? `export COPILOT_PROVIDER_TYPE="anthropic"
export COPILOT_PROVIDER_BASE_URL="${baseUrl}"
export COPILOT_PROVIDER_API_KEY="not-needed"
export COPILOT_OFFLINE="true"
export COPILOT_MODEL="claude-opus-5"`
                    : `export COPILOT_PROVIDER_TYPE="openai"
export COPILOT_PROVIDER_BASE_URL="${baseUrl}/v1"
export COPILOT_PROVIDER_API_KEY="not-needed"
export COPILOT_OFFLINE="true"
export COPILOT_MODEL="openai/gpt-5.6-luna"`
                  : config;
  const piMcpConfig = `{
  "mcpServers": {
    "trogonai": {
      "url": "${baseUrl}/v1/mcp"
    }
  }
}`;
  const copilotMcpConfig = `{
  "mcpServers": {
    "trogonai": {
      "type": "http",
      "url": "${baseUrl}/v1/mcp"
    }
  }
}`;
  const gatewayLlmEndpoints = `${baseUrl}
${baseUrl}/v1  # for OpenAI API-compatible agents`;
  const gatewayMcpEndpoint = `${baseUrl}/v1/mcp`;
  const showsConfigDocs = ['Codex', 'OpenCode', 'Kilo Code', 'Hermes', 'Pi', 'Grok'].includes(selectedAgent);
  const isConfigDoc = (label: string) =>
    showsConfigDocs || label.includes('settings') || (isCopilot && label.includes('provider'));

  const picker = (
    <>
      <div className="flex flex-col gap-2">
        <p className="micro text-primary-ink">Step 3 · agent setup</p>
        <h2 className="text-foreground text-2xl font-semibold tracking-[-0.03em] sm:text-[28px]">Set up your agent</h2>
        <p className="text-muted-foreground max-w-2xl text-[15px] leading-6">
          Choose your agent and follow the setup steps.
        </p>
      </div>
      <div className="flex flex-col gap-3">
        <span className="text-foreground text-[13px] font-medium">Agents</span>
        <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
          {agents.map(({ icon: Icon, logo, name }) => {
            const selected = selectedAgent === name;
            return (
              <button
                key={name}
                type="button"
                aria-pressed={selected}
                onClick={() => setSelectedAgent(name)}
                className={cn(
                  'flex min-h-24 cursor-pointer flex-col items-start justify-between gap-4 rounded-xl border p-4 text-left transition-colors focus-visible:ring-2 focus-visible:ring-ring/70 focus-visible:outline-none',
                  selected
                    ? 'border-primary/50 bg-primary/8'
                    : 'border-border/80 bg-background/35 hover:border-border hover:bg-background/60',
                )}
              >
                <span className="text-muted-foreground flex size-7 items-center justify-center">
                  <ProviderMark icon={Icon} logo={logo} />
                </span>
                <span className="text-foreground text-sm font-medium">{name}</span>
              </button>
            );
          })}
        </div>
      </div>
    </>
  );

  if (selectedAgent === 'Claude Code') {
    return (
      <div className="flex flex-col gap-7">
        {picker}
        <NativeClaudeCode />
        <details className="text-sm">
          <summary className="text-primary-ink cursor-pointer font-medium">
            Optional TrogonAI tools for Claude Code
          </summary>
          <div className="flex flex-col gap-2 pt-3">
            <p>
              If your administrator provides an HTTP MCP server, replace the example URL with its approved endpoint.
              This adds tools to Claude Code for your user account. Model requests stay in Claude Code.
            </p>
            <CopyCode
              label="terminal"
              code="claude mcp add --scope user --transport http trogonai https://your-console-host/mcp"
            />
            <a
              href="https://code.claude.com/docs/en/mcp"
              target="_blank"
              rel="noreferrer"
              className="underline underline-offset-4"
            >
              Claude Code MCP guide
            </a>
          </div>
        </details>
      </div>
    );
  }

  const setup = agentSetups[selectedAgent]!;
  return (
    <div className="flex flex-col gap-7">
      {picker}
      <div className="divide-border/70 border-border/70 flex flex-col divide-y border-t">
        <div className="grid gap-3 py-5 sm:grid-cols-[2.5rem_1fr]">
          <span className="text-muted-foreground font-mono text-[12px]">01</span>
          <div className="flex flex-col gap-2">
            <h3 className="text-foreground text-sm font-semibold">Open {setup.configFile}</h3>
            <p className="text-muted-foreground text-[13px] leading-5">
              {isCopilot ? (
                <>Use the profile loaded by the shell where you run Copilot, such as </>
              ) : (
                <>Open {selectedAgent}&apos;s settings file. Create it if it is not there yet. Start with </>
              )}
              <code className="bg-muted text-foreground rounded px-1.5 py-0.5 font-mono text-[12px]">
                {setup.configPath}
              </code>
              .
            </p>
            {setup.docs?.some((doc) => isConfigDoc(doc.label)) ? (
              <div className="flex flex-wrap gap-x-4 gap-y-1 text-[12px]">
                {setup.docs
                  .filter((doc) => isConfigDoc(doc.label))
                  .map((doc) => (
                    <a
                      key={doc.href}
                      href={doc.href}
                      target="_blank"
                      rel="noreferrer"
                      className="text-muted-foreground hover:text-foreground inline-flex cursor-pointer items-center gap-1 underline-offset-4 hover:underline"
                    >
                      {doc.label} <ExternalLinkIcon className="size-3" aria-hidden="true" />
                    </a>
                  ))}
              </div>
            ) : null}
          </div>
        </div>
        <div className="grid gap-3 py-5 sm:grid-cols-[2.5rem_1fr]">
          <span className="text-muted-foreground font-mono text-[12px]">02</span>
          <div className="flex flex-col gap-2">
            <h3 className="text-foreground text-sm font-semibold">
              {isCopilot
                ? 'Add the environment variables'
                : setup.gatewayConfig
                  ? 'Use TrogonAI as an AI gateway'
                  : 'Paste or merge in the config'}
            </h3>
            <p className="text-muted-foreground text-[13px] leading-5">
              {setup.gatewayConfig
                ? 'Point your agent base URL at one of these endpoints. No authentication is required.'
                : isCopilot
                  ? 'Add these exports, then start a new shell or reload the profile.'
                  : selectedAgent === 'Codex'
                    ? 'Merge these lines into your existing config.toml.'
                    : selectedAgent === 'OpenCode' || selectedAgent === 'Kilo Code'
                      ? 'Use this as the whole file, or merge these keys into your existing config.'
                      : selectedAgent === 'Hermes'
                        ? 'Merge these blocks into your existing config.yaml rather than replacing the file.'
                        : 'Merge these keys into your existing settings.'}
            </p>
            {isCopilot ? (
              <Segmented
                label="Copilot provider type"
                size="sm"
                className="w-fit"
                value={copilotProvider}
                onChange={setCopilotProvider}
                options={[
                  { value: 'anthropic', label: 'Anthropic' },
                  { value: 'openai', label: 'OpenAI' },
                ]}
              />
            ) : null}
            {setup.gatewayConfig ? (
              <CopyCode label="LLM endpoint" code={gatewayLlmEndpoints} />
            ) : (
              <CopyCode label={setup.configFile} code={agentConfig} />
            )}
          </div>
        </div>
        <div className="grid gap-3 py-5 sm:grid-cols-[2.5rem_1fr]">
          <span className="text-muted-foreground font-mono text-[12px]">03</span>
          <div className="flex flex-col gap-2">
            <h3 className="text-foreground text-sm font-semibold">
              {setup.copilotMcpConfig || setup.gatewayConfig
                ? 'Use TrogonAI as an MCP gateway'
                : `Connect ${selectedAgent} to TrogonAI`}
            </h3>
            <p className="text-muted-foreground text-[13px] leading-5">{setup.connectInstruction}</p>
            {setup.mcpConfig ? <CopyCode label=".mcp.json" code={piMcpConfig} /> : null}
            {setup.copilotMcpConfig ? <CopyCode label="~/.copilot/mcp-config.json" code={copilotMcpConfig} /> : null}
            {setup.gatewayConfig ? <CopyCode label="MCP endpoint" code={gatewayMcpEndpoint} /> : null}
            {setup.docs?.some((doc) => doc.label.includes('MCP')) ? (
              <div className="flex flex-wrap gap-x-4 gap-y-1 text-[12px]">
                {setup.docs
                  .filter((doc) => doc.label.includes('MCP'))
                  .map((doc) => (
                    <a
                      key={doc.href}
                      href={doc.href}
                      target="_blank"
                      rel="noreferrer"
                      className="text-muted-foreground hover:text-foreground inline-flex cursor-pointer items-center gap-1 underline-offset-4 hover:underline"
                    >
                      {doc.label} <ExternalLinkIcon className="size-3" aria-hidden="true" />
                    </a>
                  ))}
              </div>
            ) : null}
          </div>
        </div>
        <div className="grid gap-3 py-5 sm:grid-cols-[2.5rem_1fr]">
          <span className="text-muted-foreground font-mono text-[12px]">04</span>
          <div className="flex flex-col gap-2">
            <h3 className="text-foreground text-sm font-semibold">Run {selectedAgent} and send a test prompt</h3>
            <CopyCode label="terminal" code={setup.runCommand} />
            <CopyCode label={`${selectedAgent} prompt`} code={setup.testPrompt} />
          </div>
        </div>
        <div className="grid gap-3 py-5 sm:grid-cols-[2.5rem_1fr]">
          <span className="text-muted-foreground font-mono text-[12px]">05</span>
          <button
            type="button"
            className="bg-primary/10 text-primary-ink hover:bg-primary/15 flex w-fit cursor-pointer items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-sm font-medium"
          >
            <CheckIcon className="size-4" aria-hidden="true" /> Verify the request reached TrogonAI
          </button>
        </div>
      </div>
    </div>
  );
}

const consoleControls = [
  {
    icon: PlugZapIcon,
    to: '/providers',
    title: 'Provider connections',
    description: 'Connect model providers and manage their credentials.',
  },
  {
    icon: KeyRoundIcon,
    to: '/secrets',
    title: 'Secrets',
    description: 'Manage credentials and their lifecycle in vaults.',
  },
  {
    icon: WebhookIcon,
    to: '/sources',
    title: 'Sources',
    description: 'Receive events through webhooks and provider integrations.',
  },
  {
    icon: CalendarClockIcon,
    to: '/schedules',
    title: 'Schedules',
    description: 'Send messages once or on a recurring schedule.',
  },
  {
    icon: NetworkIcon,
    to: '/workspaces',
    title: 'Workspaces',
    description: 'Group folders and projects in a workspace.',
  },
  {
    icon: FolderKanbanIcon,
    to: '/projects',
    title: 'Projects',
    description: 'Keep vaults, credentials, and environments scoped to a project.',
  },
  {
    icon: Layers3Icon,
    to: '/environments',
    title: 'Environments',
    description: 'Choose where vaults live, such as staging or production.',
  },
  {
    icon: KeySquareIcon,
    to: '/keys',
    title: 'Encryption keys',
    description: 'Manage the keys and backends that protect your data.',
  },
] as const;

function ConsoleControlsStep({ onNavigate }: { onNavigate: () => void }) {
  return (
    <div className="flex flex-col gap-8">
      <div className="flex flex-col gap-2">
        <h2 className="text-foreground text-2xl font-semibold tracking-[-0.03em] sm:text-[28px]">Run it your way</h2>
        <p className="text-muted-foreground max-w-2xl text-[15px] leading-6">
          Manage model connections, incoming events, and the resources your projects use.
        </p>
      </div>
      <ul className="grid gap-x-5 gap-y-2 sm:grid-cols-2">
        {consoleControls.map(({ icon: Icon, to, title, description }) => (
          <li key={to}>
            <Link
              to={to}
              onClick={(event) => {
                if (
                  !event.defaultPrevented &&
                  event.button === 0 &&
                  !event.metaKey &&
                  !event.ctrlKey &&
                  !event.shiftKey &&
                  !event.altKey
                ) {
                  onNavigate();
                }
              }}
              className="group hover:bg-foreground/5 focus-visible:bg-foreground/5 focus-visible:ring-ring/70 flex h-full items-start gap-3 rounded-lg px-3 py-2.5 transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset"
            >
              <span className="border-primary/20 bg-primary/10 text-primary-ink flex size-8 shrink-0 items-center justify-center rounded-md border">
                <Icon className="size-4" aria-hidden="true" />
              </span>
              <div className="flex min-w-0 flex-col gap-1">
                <h3 className="text-foreground flex items-center gap-1.5 text-sm leading-5 font-semibold">
                  {title}
                  <ArrowUpRightIcon
                    className="text-muted-foreground size-3 shrink-0 opacity-0 transition-opacity group-hover:opacity-100 group-focus-visible:opacity-100"
                    aria-hidden="true"
                  />
                </h3>
                <p className="text-muted-foreground text-[13px] leading-5">{description}</p>
              </div>
            </Link>
          </li>
        ))}
      </ul>
    </div>
  );
}

function readInitialOpen(): boolean {
  if (import.meta.env.MODE === 'test') return false;
  try {
    return localStorage.getItem(onboardingStorageKey) !== 'true';
  } catch {
    return true;
  }
}

export function OnboardingDialog() {
  const [open, setOpen] = useState(readInitialOpen);
  const [step, setStep] = useState(0);
  const isFinalStep = step === steps.length - 1;
  const current = steps[step]!;
  const CurrentIcon = current.icon;
  const footerCopy = [
    'Start with the defaults, then tune each piece from the console.',
    'Keys are stored securely and agents never see them.',
    'Use TrogonAI from your preferred agent, or skip this step and start exploring with the built-in chat.',
    'Find these controls in the console sidebar whenever you need them.',
  ][step];

  const finish = () => {
    try {
      localStorage.setItem(onboardingStorageKey, 'true');
    } catch {
      // The dialog should remain dismissible when storage is unavailable.
    }
    setOpen(false);
  };

  const close = (nextOpen: boolean) => {
    if (!nextOpen) finish();
    else setOpen(true);
  };

  const goNext = () => {
    if (isFinalStep) finish();
    else setStep((currentStep) => currentStep + 1);
  };

  const goBack = () => setStep((currentStep) => Math.max(0, currentStep - 1));

  const content: ReactNode = [
    <WelcomeStep key="welcome" />,
    <ConnectStep key="connect" />,
    <WorkspaceStep key="workspace" />,
    <ConsoleControlsStep key="console-controls" onNavigate={finish} />,
  ][step];

  return (
    <Dialog open={open} onOpenChange={close}>
      <DialogContent
        showCloseButton={false}
        className="h-[calc(100vh-2rem)] max-h-[calc(100vh-2rem)] max-w-[calc(100%-1rem)] gap-0 overflow-hidden rounded-xl p-0 sm:max-w-5xl"
      >
        <div className="flex h-full min-h-0 flex-col md:flex-row">
          <aside className="border-border/80 bg-sidebar/70 hidden w-56 shrink-0 flex-col border-r p-5 md:flex">
            <div className="border-border/70 flex items-center gap-2.5 border-b pb-5">
              <span className="keycap-primary flex size-9 items-center justify-center rounded-lg">
                <SparklesIcon className="size-4" aria-hidden="true" />
              </span>
              <div className="flex flex-col gap-0.5 leading-none">
                <span className="text-foreground text-sm font-semibold tracking-tight">TrogonAI</span>
                <span className="micro text-muted-foreground text-[9px]">Console setup</span>
              </div>
            </div>
            <nav aria-label="Onboarding progress" className="flex flex-col gap-1.5 pt-6">
              {steps.map((item, index) => {
                const Icon = item.icon;
                const isCurrent = index === step;
                const isComplete = index < step;
                return (
                  <button
                    key={item.title}
                    type="button"
                    disabled={index > step}
                    aria-current={isCurrent ? 'step' : undefined}
                    onClick={() => setStep(index)}
                    className={cn(
                      'flex items-center gap-3 rounded-lg px-3 py-2.5 text-left text-[13px] transition-colors focus-visible:ring-2 focus-visible:ring-ring/70 focus-visible:outline-none disabled:cursor-default disabled:opacity-45',
                      isCurrent && 'bg-sidebar-accent text-sidebar-accent-foreground',
                      !isCurrent && !isComplete && 'text-muted-foreground',
                      isComplete && 'text-foreground hover:bg-foreground/5',
                    )}
                  >
                    <span
                      className={cn(
                        'flex size-6 shrink-0 items-center justify-center rounded-md border text-[11px]',
                        isCurrent && 'border-primary/30 bg-primary/15 text-primary-ink',
                        isComplete && 'border-primary/30 bg-primary/10 text-primary-ink',
                        !isCurrent && !isComplete && 'border-border text-muted-foreground',
                      )}
                    >
                      {isComplete ? (
                        <CheckIcon className="size-3.5" aria-hidden="true" />
                      ) : (
                        <Icon className="size-3.5" aria-hidden="true" />
                      )}
                    </span>
                    <span>{item.title}</span>
                  </button>
                );
              })}
            </nav>
            <div className="border-border/70 text-muted-foreground mt-auto flex flex-col gap-2 border-t pt-4 text-[11px] leading-4">
              <span className="flex items-center gap-2">
                <span className="led size-1.5 rounded-full [--led:var(--success)]" aria-hidden="true" />
                Console ready
              </span>
              <span>Your workspace stays yours.</span>
            </div>
          </aside>
          <section className="flex min-h-0 min-w-0 flex-1 flex-col">
            <div className="border-border/70 flex items-center justify-between gap-4 border-b px-5 py-4 sm:px-8">
              <div className="text-muted-foreground flex items-center gap-2 text-[12px] md:hidden">
                <CurrentIcon className="text-primary-ink size-3.5" aria-hidden="true" />
                <span>
                  Step {step + 1} of {steps.length}
                </span>
              </div>
              <span className="text-muted-foreground hidden text-[12px] md:inline">
                Step {step + 1} of {steps.length}
              </span>
              <Button type="button" variant="ghost" size="sm" onClick={finish} className="text-muted-foreground -mr-2">
                Later
              </Button>
            </div>
            <div className="min-h-0 flex-1 overflow-y-auto px-5 py-7 sm:px-8 sm:py-8">{content}</div>
            <footer className="border-border/70 bg-muted/25 flex flex-col gap-4 border-t px-5 py-4 sm:flex-row sm:items-center sm:justify-between sm:px-8">
              <p className="text-muted-foreground text-[12px] leading-4">{footerCopy}</p>
              <div className="flex items-center justify-between gap-2 sm:justify-end">
                <Button type="button" variant="ghost" size="sm" onClick={goBack} disabled={step === 0}>
                  <ChevronLeftIcon data-icon="inline-start" /> Back
                </Button>
                <Button type="button" size="sm" onClick={goNext}>
                  {isFinalStep ? 'Finish' : 'Continue'}
                  {isFinalStep ? <CheckIcon data-icon="inline-end" /> : <ArrowRightIcon data-icon="inline-end" />}
                </Button>
              </div>
            </footer>
          </section>
        </div>
        <DialogTitle className="sr-only">TrogonAI Console onboarding</DialogTitle>
        <DialogDescription className="sr-only">
          A guided setup for connecting providers, setting up your agent, and exploring the console.
        </DialogDescription>
      </DialogContent>
    </Dialog>
  );
}
