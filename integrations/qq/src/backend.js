import { spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { fileURLToPath } from 'node:url';

export async function startBackend(config, { signal } = {}) {
  signal?.throwIfAborted();
  if (config.backend.mode === 'external') return { ...config.backend, stop: async () => {} };
  const token = randomBytes(32).toString('base64url');
  const binary = config.backend.binary;
  const child = spawn(binary, ['server', '--host', '127.0.0.1', '--port', '0'], {
    cwd: fileURLToPath(new URL('../../../', import.meta.url)),
    env: { ...process.env, PEPSI_CODE_SERVER_TOKEN: token },
    stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true,
  });
  // Never print backend logs to QQ or relay environment/config credentials.
  child.stderr.resume();
  const stop = async () => {
    if (!child.pid || child.exitCode !== null || child.signalCode !== null) return;
    await new Promise((resolve) => {
      child.once('exit', resolve);
      child.kill();
    });
  };
  try {
    const url = await new Promise((resolve, reject) => {
      let output = '';
      const timer = setTimeout(() => finish(reject, new Error('Rust 后端服务启动超时，请检查 pepsicode 可执行文件')), 30000);
      const abort = () => finish(reject, new Error('Rust 后端服务启动已取消'));
      const finish = (fn, value) => {
        clearTimeout(timer);
        signal?.removeEventListener('abort', abort);
        child.stdout.off('data', onData);
        child.stdout.resume();
        fn(value);
      };
      const onData = (chunk) => {
        output = (output + chunk.toString()).slice(-8192);
        const match = output.match(/pepsicode server listening on (ws:\/\/127\.0\.0\.1:\d+)/);
        if (match) finish(resolve, match[1]);
      };
      signal?.addEventListener('abort', abort, { once: true });
      if (signal?.aborted) return abort();
      child.once('error', () => finish(reject, new Error('无法启动 pepsicode 后端，请先运行 cargo build --release 或检查 backend.binary')));
      child.once('exit', () => finish(reject, new Error('pepsicode 后端已退出；请运行 pepsicode --self-test 检查')));
      child.stdout.on('data', onData);
    });
    return { url, token, stop, child };
  } catch (error) {
    await stop();
    throw error;
  }
}
