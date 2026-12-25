// Genera la referencia de paridad con server.js en una VM aislada: sin red ni archivos personales.
const fs = require('fs');
const vm = require('vm');
const path = require('path');
const now = Date.parse('2026-12-25T15:00:00-03:00');
const bucket = (n) => ({ input: n, cacheRead: 2*n, cacheWrite: 3*n, output: n, total: 7*n, effective: 5*n, turns: 1 });
const session = (id, state, provider, extra = {}) => ({ id: `${provider}:${id}`, sessionId: id, provider, providerLabel: provider.toUpperCase(), projectName: `Proyecto ${id}`, title: `Consola ${id}`, workspace: 'E:/prueba', state, isOpen: true, updatedAt: now - 1000, tokens: bucket(2), lastMessage: 'hola', ...extra });
const input = {
  now,
  config: { port: 0, remoteAuthToken: 'test-token', ntfyTopic: 'test-topic', sshHosts: [] },
  claude: {
    sessions: [session('a', 'running', 'claude'), session('b', 'waiting_input', 'claude'), session('agent', 'waiting_approval', 'claude', { isSubagent: true })],
    dailyTokens: { '2026-12-25': bucket(4), '2026-12-21': bucket(3) }, modelTokens: { opus: bucket(4) },
    planQuota: { available: true, stale: false, fiveHourPct: 12.6, sevenDayPct: 81, nextWeeklyResetAt: now + 4*86400000, nextFiveHourResetAt: now + 3600000, lastReset: { id: 'reset:sample', fromPct: 90, toPct: 3, savedPct: 87, isBonus: true } }
  },
  agy: {
    sessions: [session('agy', 'waiting_approval', 'agy')], dailyTokens: { '2026-12-25': bucket(6) },
    agyQuota: { fiveHourPct: 5.1, sevenDayPct: 11, sevenDayPctExact: 11.4, fiveHour: bucket(1), sevenDay: bucket(2), oneHour: bucket(3), burnRatePerHour: 25, estimated: true, providerStatus: { state: 'unknown' }, pool: { tokens: 125, limit: 330000000 }, nextWeeklyResetAt: now + 2*86400000 }
  },
  codex: {
    sessions: [session('x', 'closed', 'codex', { isOpen: false })], dailyTokens: { '2026-12-23': bucket(2) },
    codexQuota: { fiveHourPct: 22.3, sevenDayPct: 31.7, updatedAt: now, stale: false, nextFiveHourResetAt: now + 7200000, nextWeeklyResetAt: now + 3*86400000 }
  },
  hooksStatus: { claudeInstalled: false, agyInstalled: false, claudeStatus: 'missing', agyStatus: 'missing', hookScriptPath: 'fixture' }
};
class FrozenDate extends Date {
  constructor(...args) { super(...(args.length ? args : [now])); }
  static now() { return now; }
}
class Remote {
  constructor({ config }) { this.config = config; this.ntfyConnected = false; }
  getActiveRemoteSessions() { return []; }
  getRemoteSetupSnippets() {
    const c = this.config;
    return { topic: c.ntfyTopic, relayUrl: `https://ntfy.sh/${c.ntfyTopic}`, directUrl: `http://TU_IP_LOCAL:${c.port}/api/remote/report`, localIps: [], bashRelayDaemon: '', psRelayOneLiner: '', claudeRemoteHookJson: '' };
  }
  sendOutboundAlertPush() {}
}
class Tunnel {
  constructor({ config }) { this.config = config; }
  getStatus() { return { enabled: !!this.config.tunnelEnabled, status: 'stopped', publicUrl: '', error: '', binaryInstalled: false }; }
}
const deps = {
  './collectors/agyCollector': { collectAgyData: () => structuredClone(input.agy) },
  './collectors/claudeCollector': { collectClaudeData: () => structuredClone(input.claude) },
  './collectors/codexCollector': { collectCodexData: () => structuredClone(input.codex) },
  './collectors/remoteManager': { RemoteManager: Remote },
  './services/tunnelManager': { TunnelManager: Tunnel },
  './services/hooksManager': { getHooksStatus: () => input.hooksStatus },
  './services/windowFocuser': {}, './services/conversationReader': {}, './services/remoteResponder': {},
  './services/usageHistory': { createUsageHistoryStore: () => ({ record() {} }) },
  './services/projectUsage': { createProjectUsageAggregator: () => ({}) },
  './services/processCounter': { getCounts: () => ({ claude: 0, codex: 0, agy: 0, updatedAt: null }) },
  './services/quotaThresholds': { createQuotaThresholdNotifier: () => () => {} }
};
let handler;
const root = path.resolve(__dirname, '../../..');
const context = {
  module: { exports: {} }, __dirname: path.join(root, 'src'), URL, Buffer, Date: FrozenDate, console, setTimeout,
  require(name) {
    if (name === 'http') return { createServer(cb) { handler = cb; return {}; } };
    if (name === 'fs') return { existsSync: () => true, readFileSync: () => JSON.stringify(input.config), writeFileSync() {} };
    if (deps[name]) return deps[name];
    return require(name);
  }
};
vm.runInNewContext(fs.readFileSync(path.join(root, 'src/server.js'), 'utf8'), context);
context.module.exports.createWidgetServer().getSnapshot();
function get(url) {
  let result;
  handler({ url, method: 'GET', headers: { host: '127.0.0.1:0' }, socket: { remoteAddress: '127.0.0.1' } }, {
    writeHead() {}, end(raw) { result = JSON.parse(raw); }
  });
  if (!result) throw new Error(`Sin respuesta para ${url}`);
  return result;
}
fs.writeFileSync(path.join(__dirname, 'reference.json'), JSON.stringify({ input, state: get('/api/state'), compact: get('/api/widget/compact') }, null, 2));
