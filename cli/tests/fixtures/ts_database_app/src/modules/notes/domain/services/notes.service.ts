import type { ModelGatewayClient, OpenTelemetryCollector } from '@forklaunch/core/http';

// Answers come from the model gateway; nothing is stored (no Orm, no entities).
export class BaseNotesService {
  constructor(
    private readonly otel: OpenTelemetryCollector,
    private readonly models: ModelGatewayClient
  ) {}

  async answer(question: string): Promise<string> {
    this.otel.info('answering');
    return String(await this.models.complete({ prompt: question }));
  }
}
