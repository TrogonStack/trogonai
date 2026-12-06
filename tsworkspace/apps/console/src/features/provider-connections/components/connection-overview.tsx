import { Link } from '@tanstack/react-router';
import { CredentialBindingLifecycle } from '@trogonai/proto';
import { ArrowUpRightIcon } from 'lucide-react';
import type { ReactNode } from 'react';

import { Chip, ScopeChip } from '@/components/lifecycle-badge';
import { buttonVariants } from '@/components/ui/button';

import { eligibilityLabels, protocolLabels } from '../domain/labels';
import { describeAuthentication, describeEndpoint, type ConnectionView } from '../domain/view';

function Fact({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <dt className="micro text-muted-foreground text-[10px]">{label}</dt>
      <dd className="text-[13px] [overflow-wrap:anywhere] whitespace-normal">{children}</dd>
    </div>
  );
}

export function ConnectionOverview({ connection }: { connection: ConnectionView }) {
  const binding =
    connection.activeBinding ??
    connection.bindings.find((candidate) => candidate.lifecycle === CredentialBindingLifecycle.PENDING);

  return (
    <div className="bg-surface-deep/40 grid gap-6 p-5 whitespace-normal lg:grid-cols-[minmax(0,1fr)_minmax(0,1fr)]">
      <div className="flex min-w-0 flex-col gap-5">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <h3 className="text-sm font-medium">Connection details</h3>
          <Link
            to="/providers/$connectionId"
            params={{ connectionId: connection.id }}
            className={buttonVariants({ variant: 'outline', size: 'sm' })}
          >
            Manage connection
            <ArrowUpRightIcon data-icon="inline-end" />
          </Link>
        </div>
        {connection.description ? <p className="text-muted-foreground text-[13px]">{connection.description}</p> : null}
        <dl className="grid gap-4 sm:grid-cols-2">
          <Fact label="Endpoint">
            <span className="font-mono text-xs">{describeEndpoint(connection.endpoint)}</span>
          </Fact>
          <Fact label="Access scope">
            <ScopeChip scope={connection.accessScope} />
          </Fact>
          <Fact label={connection.activeBinding || !binding ? 'Authentication' : 'Pending authentication'}>
            {binding ? describeAuthentication(binding.authentication) : 'No active credential binding'}
          </Fact>
          <Fact label="Routing policy">
            {eligibilityLabels[connection.eligibility]} · preference {connection.preference > 0 ? '+' : ''}
            {connection.preference}
          </Fact>
          <Fact label="Protocols">
            <span className="flex flex-wrap gap-1.5">
              {connection.protocols.map((protocol) => (
                <Chip key={protocol}>{protocolLabels[protocol]}</Chip>
              ))}
            </span>
          </Fact>
          <Fact label="Provider">
            <span className="font-mono text-xs">{connection.providerId}</span>
          </Fact>
        </dl>
      </div>
      <section aria-label="Allowed models" className="flex min-w-0 flex-col gap-3">
        <div className="flex items-center justify-between gap-2">
          <h3 className="text-sm font-medium">Allowed models</h3>
          <span className="text-muted-foreground font-mono text-xs tabular-nums">{connection.models.length}</span>
        </div>
        <p className="text-muted-foreground text-xs">
          Models configured for this connection. Availability depends on its status and routing policy.
        </p>
        {connection.models.length > 0 ? (
          <ul className="border-border divide-border flex max-h-72 flex-col divide-y overflow-y-auto rounded-md border">
            {connection.models.map((model) => (
              <li key={model.identifier} className="flex flex-col gap-1 px-3 py-2.5">
                <span className="font-mono text-xs [overflow-wrap:anywhere]">{model.identifier}</span>
                {model.catalogPin ? (
                  <span className="text-muted-foreground text-xs">Catalog version {model.catalogPin.version}</span>
                ) : null}
                {model.providerRevision ? (
                  <span className="text-muted-foreground text-xs [overflow-wrap:anywhere]">
                    Provider revision {model.providerRevision}
                  </span>
                ) : null}
              </li>
            ))}
          </ul>
        ) : (
          <p className="text-muted-foreground text-[13px]">No models configured.</p>
        )}
      </section>
    </div>
  );
}
