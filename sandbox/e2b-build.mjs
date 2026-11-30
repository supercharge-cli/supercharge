// Build the E2B "supercharge-build" template in E2B's cloud.
// The build runs remotely, so it does NOT use local RAM (the CLI's
// `e2b template create` builds with local Docker and can exhaust memory).
//
//   E2B_API_KEY=... node sandbox/e2b-build.mjs
//
// Then: Sandbox.create('supercharge-build')
import { Template, defaultBuildLogger } from 'e2b';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

const here = dirname(fileURLToPath(import.meta.url));
const dockerfile = readFileSync(join(here, 'e2b-build.Dockerfile'), 'utf8');

const info = await Template.build(Template().fromDockerfile(dockerfile), 'supercharge-build', {
  cpuCount: Number(process.env.E2B_CPU ?? 16),
  memoryMB: Number(process.env.E2B_MEM_MB ?? 16384),
  skipCache: process.argv.includes('--no-cache'),
  onBuildLogs: defaultBuildLogger({ minLevel: 'info' }),
});
console.log('BUILD OK', JSON.stringify(info));
