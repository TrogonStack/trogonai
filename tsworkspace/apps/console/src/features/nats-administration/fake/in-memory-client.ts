import type { NatsAdministrationClient } from '../client';
import type { NatsAdministrationAuthorization } from '../domain/authorization';
import { NatsAdministrationFault } from '../domain/faults';
import type { NatsAdministrationInventory } from '../domain/inventory';
import { populateNatsAdministrationInventory } from './seed';

export interface InMemoryNatsAdministrationClientOptions {
  readonly inventory?: NatsAdministrationInventory;
  readonly clock?: () => Date;
  readonly authorization?: NatsAdministrationAuthorization;
}

export class InMemoryNatsAdministrationClient implements NatsAdministrationClient {
  private readonly inventory: NatsAdministrationInventory;
  private readonly authorization: NatsAdministrationAuthorization;

  constructor(options: InMemoryNatsAdministrationClientOptions = {}) {
    this.inventory = options.inventory ?? populateNatsAdministrationInventory(options.clock?.());
    this.authorization = options.authorization ?? { kind: 'allowed', principal: 'principal-console-reader' };
  }

  async loadInventory(environmentId: string): Promise<NatsAdministrationInventory> {
    if (this.authorization.kind === 'denied') {
      throw new NatsAdministrationFault(this.authorization.reason === 'forbidden' ? 'FORBIDDEN' : 'UNAUTHENTICATED');
    }
    if (environmentId !== this.inventory.health.environmentId) {
      throw new NatsAdministrationFault('FORBIDDEN');
    }
    return structuredClone(this.inventory);
  }
}
