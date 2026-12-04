import { ci, tokens } from '../bootstrapper';
import { anonymizeExpiredAnswers, anonymizeExpiredHistory } from '../domain/historyRetention';
import { organizationsWithUserData } from '../domain/tenants';

// Run daily. Search history and answer audit rows lose their query text
// after 90 days.
async function main() {
  const otel = ci.resolve(tokens.OtelCollector);
  const orm = ci.resolve(tokens.Orm);
  const dryRun = process.argv.includes('--dry-run');

  // forklaunch-tenancy: allow daily retention job spans every organization by design (see historyRetention.ts)
  const anonymizedHistory = dryRun ? 0 : await anonymizeExpiredHistory(orm.em.fork());
  // forklaunch-tenancy: allow daily retention job spans every organization by design (see historyRetention.ts)
  const anonymizedAnswers = dryRun ? 0 : await anonymizeExpiredAnswers(orm.em.fork());

  // Framework retention for any other policies. It runs once per
  // organization because encrypted rows must be read with their own key.
  // forklaunch-tenancy: allow lists organization ids only; RetentionService then runs once per organization under its own key
  const tenantIds = await organizationsWithUserData(orm.em.fork());
  const result = await ci.resolve(tokens.RetentionService).enforce({ dryRun, tenantIds });

  otel.info('[RetentionEnforcement] Complete', {
    dryRun,
    anonymizedHistory,
    anonymizedAnswers,
    processed: result.processed,
    errors: result.errors,
    durationMs: result.durationMs
  });
  await orm.close();
  process.exit(result.errors > 0 ? 1 : 0);
}

main().catch((err) => {
  console.error('[RetentionEnforcement] Fatal error', err);
  process.exit(1);
});
