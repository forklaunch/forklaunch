import { EntityManager } from '@mikro-orm/core';
import { LedgerRecord } from '../../persistence/entities';

export class BaseLedgerService {
  constructor(private readonly em: EntityManager) {}

  async total(): Promise<number> {
    return (await this.em.findAll(LedgerRecord)).length;
  }
}
