// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFileSync, spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';

export interface StartedFixture<T> {
  info: T;
  stop: () => Promise<void>;
}

function resolveFixtureBinary(
  testBinaryName: string,
  workspaceRoot: string,
  env: NodeJS.ProcessEnv,
): string {
  const output = execFileSync(
    'cargo',
    [
      'build',
      '--locked',
      '-p',
      'harnx-review',
      '--test',
      testBinaryName,
      '--message-format=json',
    ],
    {
      cwd: workspaceRoot,
      env,
      encoding: 'utf8',
    },
  );
  for (const line of output.split('\n')) {
    if (!line.trim()) continue;
    const msg = JSON.parse(line) as {
      reason?: string;
      target?: { name?: string };
      executable?: string | null;
    };
    if (
      msg.reason === 'compiler-artifact' &&
      msg.target?.name === testBinaryName &&
      msg.executable
    ) {
      return msg.executable;
    }
  }
  throw new Error(
    `Unable to resolve ${testBinaryName} executable; build with \`cargo build --locked -p harnx-review --test ${testBinaryName}\`.`,
  );
}

export async function startCargoFixture<T>(testBinaryName: string): Promise<StartedFixture<T>> {
  const reviewWebDir = path.resolve(import.meta.dirname, '../..');
  const workspaceRoot = path.resolve(reviewWebDir, '..');
  const distDir = path.join(reviewWebDir, 'dist');
  if (!fs.existsSync(path.join(distDir, 'index.html'))) {
    throw new Error(`Missing production build at ${distDir}; run \`pnpm build\` first.`);
  }

  const cargoEnv: NodeJS.ProcessEnv = {
    ...process.env,
    PROTOC: process.env.PROTOC || '/usr/bin/protoc',
  };

  const fixtureBin = resolveFixtureBinary(testBinaryName, workspaceRoot, cargoEnv);

  const child: ChildProcessWithoutNullStreams = spawn(fixtureBin, ['--web-assets', distDir], {
    cwd: workspaceRoot,
    env: cargoEnv,
    stdio: ['ignore', 'pipe', 'pipe'],
  });

  let stderrBuf = '';
  child.stderr.on('data', (chunk: Buffer) => {
    stderrBuf += chunk.toString('utf8');
  });

  const stop = async () => {
    if (child.exitCode !== null || child.signalCode !== null) {
      return;
    }
    child.kill('SIGTERM');
    await new Promise<void>((resolve) => {
      const killTimer = setTimeout(() => {
        child.kill('SIGKILL');
        resolve();
      }, 5000);
      child.once('exit', () => {
        clearTimeout(killTimer);
        resolve();
      });
    });
  };

  let info: T;
  try {
    info = await new Promise<T>((resolve, reject) => {
      const rl = readline.createInterface({ input: child.stdout });
      let settled = false;
      const timer = setTimeout(() => {
        if (settled) return;
        settled = true;
        rl.close();
        reject(new Error(`Timed out waiting for ${testBinaryName} READY.\nStderr:\n${stderrBuf}`));
      }, 60_000);

      rl.on('line', (line) => {
        if (settled || !line.startsWith('READY ')) {
          return;
        }
        settled = true;
        clearTimeout(timer);
        rl.close();
        try {
          resolve(JSON.parse(line.slice('READY '.length)) as T);
        } catch (error) {
          reject(error);
        }
      });

      child.once('exit', (code) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        rl.close();
        reject(new Error(`Fixture exited prematurely with code ${code}.\nStderr:\n${stderrBuf}`));
      });
    });
  } catch (error) {
    await stop();
    throw error;
  }

  return { info, stop };
}

export async function controlPost<T>(
  baseUrl: string,
  pathSuffix: string,
  body: unknown,
): Promise<T> {
  const response = await fetch(`${baseUrl}/__fixture/${pathSuffix}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body),
  });
  if (!response.ok) {
    throw new Error(
      `Fixture control ${pathSuffix} failed: ${response.status} ${await response.text()}`,
    );
  }
  return (await response.json()) as T;
}
