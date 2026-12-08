import { expect, test } from 'claude-code/testing'
import type { TestBody } from 'claude-code/testing'

const GB = 2 ** 30

/** What `diskbar --json` prints, trimmed to one busy session. */
const REPORT = {
  version: 1,
  cpu: 150,
  mem: 6 * GB,
  out: 4 * GB,
  app: { cpu: 10, mem: 2 * GB, count: 20 },
  zombies: 0,
  disk: { ready: true, all: 11e9, listed: 4e9, archived: 0, archivedCount: 0, other: 7e9 },
  sessions: [
    {
      id: 'local_a',
      title: 'Browser tests',
      project: 'storefront-api',
      model: 'Fable 5.2',
      pid: 100,
      idleMs: 60_000,
      ended: false,
      cpu: 150,
      mem: 6 * GB,
      out: 4 * GB,
      writes: 0,
      disk: { total: 34e6, transcript: 30e6, temp: 4e6, workspace: 0 },
      procs: [
        { pid: 100, start: 1, age: 7200, name: 'claude', command: 'claude', cpu: 1, mem: GB / 4, out: 0, writes: 0, detached: false },
        { pid: 4242, start: 777, age: 115_200, name: 'Chrome', command: 'Google Chrome for Testing', cpu: 0, mem: 3 * GB, out: 3 * GB, writes: 0, detached: true },
      ],
    },
  ],
  idle: [],
}

const PANE = {
  plugin: 'session-resources',
  component: 'Pane',
  requestId: 'session-resources',
  props: {
    title: 'Claude sessions',
    isFocused: false,
    bodyColumns: 60,
    placement: 'dock',
    scroll: { offset: 0, bodyRows: 60 },
    view: {},
  },
} as const

const T0 = { input: 0, output: 0, cacheWrite: 0, cacheRead: 0, requests: 0, cost: 0, unpriced: 0 }
const USAGE = {
  usage: {
    ready: true,
    claude: { today: { ...T0, input: 1000, output: 2_000_000, cost: 41.8, requests: 3 }, days: [[20261206, { ...T0, cost: 41.8 }]] },
    codex: { today: T0, days: [] },
    antigravityQuota: { plan: 'Google AI Pro', quotas: [{ family: 'Gemini', window: '5h', leftPercent: 25, resetsAt: 0 }], credits: { ai: 0, aiMinimum: 50, prompt: 500, flow: 100 }, asOf: 1 },
    antigravity: { today: T0, days: [[20261204, { ...T0, input: 233_976, output: 957, requests: 1 }]] },
    codexLimits: { plan: 'free', primary: { usedPercent: 11, windowMinutes: 43200, resetsAt: 0 }, secondary: null, asOf: 1 },
    scannedAt: 1,
  },
  claudeLimits: { windows: [{ kind: 'five_hour', percent: 82, resetsAt: 0 }, { kind: 'seven_day', percent: 38, resetsAt: 0 }], asOf: 1 },
  apiKeys: [{ provider: 'openrouter', spent: 12.8, credits: 20, limit: 5, error: null }],
}

/** Stands in for the engine and for DiskBar; records what DiskBar was asked. */
function engine(on: Parameters<TestBody>[1], calls: string[][], report: unknown = REPORT) {
  on('command.register', () => ({ value: { command: 'session-resources' } }))
  on('ui.open', () => ({ value: { isPlaced: true } }))
  on('session.start', (_, e) => ({ cwd: e.cwd }))
  // Timers: the refresh interval never fires in a test; a one-shot fires at once.
  on('clock.every', () => ({ value: undefined }))
  on('clock.after', () => ({ value: undefined }))
  on('clock.now', () => ({ value: 1_000 }))
  on('session.id', () => ({ value: 'self-cli' }))
  on('session.usage', () => ({
    value: { startedAt: 0, context: { window: 1_000_000 }, rateLimits: [{ kind: 'five_hour', percentUsed: 82, resetsAt: '2026-12-06T12:00:00Z' }] },
  }))
  on('process.run', (_, e) => {
    calls.push([...e.argv])
    const stdout = e.argv.includes('--usage-json')
      ? JSON.stringify(USAGE)
      : e.argv.includes('--delivered') || e.argv.includes('--notify') || e.argv.includes('--notify-auto') || e.argv.includes('--claude-limits')
      ? '{}'
      : e.argv.includes('--json')
      ? JSON.stringify(report)
      : e.argv.includes('--stop')
        ? JSON.stringify([{ pid: 4242, sent: true }])
        : JSON.stringify([{ pid: 4242, alive: false }])
    return { value: { exitCode: 0, stdout, stderr: '', isStdoutTruncated: false, isStderrTruncated: false } }
  })
}

test('the pane lists sessions and flags detached processes, on every surface', async ($, on) => {
  const calls: string[][] = []
  engine(on, calls)
  await $.session.start({ cwd: '/', surface: 'desktop', isInteractive: true })

  for (const surface of ['desktop', 'terminal'] as const) {
    const ui = await $.ui.mount({ ...PANE, surface })
    expect((await ui.find({ type: 'Text', text: /memory used by AI tools/ }))?.text).toBeTruthy()
    expect((await ui.find({ type: 'Text', text: /1 detached · 3\.0 GB/ }))?.text).toBeTruthy()
    expect((await ui.find({ type: 'Text', text: /outside their sessions, using 3\.0 GB/ }))?.text).toBeTruthy()
    await ui.unmount()
  }
  expect(calls.some(c => c.includes('--json'))).toBe(true)
})

test('Stop asks first; Cancel stops nothing; confirming sends pid and start time', async ($, on) => {
  const calls: string[][] = []
  engine(on, calls)
  await $.session.start({ cwd: '/', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...PANE, surface: 'desktop' })

  await ui.press({ key: 'g-local_a' })
  expect((await ui.find({ type: 'Text', text: /Stop 1 process\?/ }))?.text).toBeTruthy()
  expect((await ui.find({ type: 'Text', text: /may still be using it/ }))?.text).toBeTruthy()

  await ui.press({ key: 'confirm-no' })
  expect(calls.some(c => c.includes('--stop'))).toBe(false)
  expect(await ui.find({ type: 'Text', text: /Stop 1 process\?/ })).toBeFalsy()

  await ui.press({ key: 'g-local_a' })
  await ui.press({ key: 'confirm-yes' })
  const stop = calls.find(c => c.includes('--stop'))
  expect(stop).toBeTruthy()
  expect(stop?.includes('4242:777')).toBe(true)
  expect(stop?.includes('--force')).toBe(false)
  await ui.unmount()
})


const NOTICE = {
  cliId: 'left-cli',
  kind: 'leftovers',
  key: '4242:777',
  title: 'Browser tests',
  text: 'Automatic notice from DiskBar ... Do not stop, kill or pause any process without asking the person first.',
  queuedAt: 1,
}
const QUEUED = {
  ...REPORT,
  sessions: [{ ...REPORT.sessions[0], cliId: 'left-cli', zombies: [] }],
  notices: { auto: true, courierAlive: true, outbox: [NOTICE], sent: {} },
}

function recordSends(on: Parameters<TestBody>[1], delivered = true) {
  const sends: { to: string; text: string }[] = []
  on('session.send', (_, e) => {
    sends.push({ to: e.to, text: e.text })
    return delivered ? { isDelivered: true } : { isDelivered: false, reason: 'session is not running' }
  })
  return sends
}

test('the pane delivers what DiskBar queued, as courier, and reports back', async ($, on) => {
  const calls: string[][] = []
  engine(on, calls, QUEUED)
  const sends = recordSends(on)
  await $.session.start({ cwd: '/', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...PANE, surface: 'desktop' })
  await ui.press({ key: 'refresh' })

  const json = calls.find(c => c.includes('--json'))
  expect(json?.includes('--courier') && json.includes('self-cli')).toBe(true)
  expect(sends.length >= 1).toBe(true)
  expect(sends[0]?.to.includes('left-cli') ?? false).toBe(true)
  expect(sends[0]?.text.includes('without asking the person first') ?? false).toBe(true)
  const rec = calls.find(c => c.includes('--delivered'))
  expect(rec?.join(' ').includes('--delivered left-cli leftovers 1')).toBe(true)
  expect((await ui.find({ type: 'Text', text: /Told just now \(left running\)/ }))?.text).toBeTruthy()
  await ui.unmount()
})

test('a failed delivery is reported to DiskBar with its reason', async ($, on) => {
  const calls: string[][] = []
  engine(on, calls, QUEUED)
  recordSends(on, false)
  await $.session.start({ cwd: '/', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...PANE, surface: 'desktop' })
  await ui.press({ key: 'refresh' })
  const rec = calls.find(c => c.includes('--delivered'))
  expect(rec?.includes('0') && rec.includes('session is not running')).toBe(true)
  expect((await ui.find({ type: 'Text', text: /Couldn't tell it: session is not running/ }))?.text).toBeTruthy()
  await ui.unmount()
})

test('the switch and Tell session go through DiskBar', async ($, on) => {
  const calls: string[][] = []
  engine(on, calls, { ...QUEUED, notices: { ...QUEUED.notices, outbox: [] } })
  recordSends(on)
  await $.session.start({ cwd: '/', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...PANE, surface: 'desktop' })
  await ui.press({ key: 'auto-notify' })
  expect(calls.some(c => c.includes('--notify-auto') && c.includes('off'))).toBe(true)
  await ui.press({ key: 'n-local_a' })
  expect(calls.some(c => c.includes('--notify') && c.includes('left-cli'))).toBe(true)
  await ui.unmount()
})

test('the pane shows when DiskBar is holding back with a session', async ($, on) => {
  const calls: string[][] = []
  const held = {
    ...QUEUED,
    sessions: [{ ...QUEUED.sessions[0], reminders: { leftovers: 'told 2× and kept going: no more reminders', heavy: null } }],
    notices: {
      ...QUEUED.notices,
      outbox: [],
      sent: { 'left-cli:leftovers': { at: 1_000, kind: 'leftovers', key: '4242:777', delivered: true, reason: null, title: 'Browser tests' } },
    },
  }
  engine(on, calls, held)
  recordSends(on)
  await $.session.start({ cwd: '/', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...PANE, surface: 'desktop' })
  expect((await ui.find({ type: 'Text', text: /left running\) · told 2× and kept going: no more reminders/ }))?.text).toBeTruthy()
  await ui.unmount()
})

test('the pane hands Claude plan limits to DiskBar', async ($, on) => {
  const calls: string[][] = []
  engine(on, calls)
  await $.session.start({ cwd: '/', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...PANE, surface: 'desktop' })
  await ui.press({ key: 'refresh' })
  const sent = calls.find(c => c.includes('--claude-limits'))
  expect(sent?.join(' ').includes('"kind":"five_hour","percentUsed":82')).toBe(true)
  await ui.unmount()
})

test('the pane shows token use, plan limits and API credit', async ($, on) => {
  const calls: string[][] = []
  engine(on, calls)
  await $.session.start({ cwd: '/', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...PANE, surface: 'desktop' })
  await ui.press({ key: 'refresh' })
  expect(calls.some(c => c.includes('--usage-json'))).toBe(true)
  expect((await ui.find({ type: 'Text', text: /tokens today · \$[0-9.]+ at API prices/ }))?.text).toBeTruthy()
  expect((await ui.find({ type: 'Text', text: /^5-hour/ }))?.text).toBeTruthy()
  expect((await ui.find({ type: 'Text', text: /^Gemini 5-hour/ }))?.text).toBeTruthy()
  expect((await ui.find({ type: 'Text', text: /OpenRouter: \$7\.20 credit left/ }))?.text).toBeTruthy()
  await ui.unmount()
})
