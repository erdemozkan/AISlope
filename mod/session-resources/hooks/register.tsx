import { atom, read, update } from 'claude-code'
import type { EngineInterface, Register } from 'claude-code'

import type { Confirm, Notice, OtherTool, Proc, Report, Sent, Session, SortKey, StopTarget, View, UsageInfo } from '../types'

const PANE = 'session-resources'
const TITLE = 'AI sessions'
const REFRESH_MS = 15_000
/** Token use and limits change slowly; DiskBar's menu bar app reads them every minute. */
const USAGE_MS = 60_000
/** Processes asked to quit get this long before forcing is offered. */
const GRACE_MS = 4_000
const ACTIVE_MS = 15 * 60_000
const IDLE_FLAG_MS = 24 * 3_600_000
const MAX_PROC_ROWS = 25
/** Where AI Slope's binary is looked for, in order. Add your own build's path if the app is not in /Applications. */
const BINARIES = [
  '/Applications/AI Slope.app/Contents/MacOS/DiskBar',
]

const EMPTY: View = {
  report: null,
  error: null,
  updatedAt: 0,
  sort: 'mem',
  expanded: [],
  confirm: null,
  notice: null,
}
// Change the tag when View's fields change: it declines older stored values.
const view = atom({ plugin: 'session-resources', key: 'view' } as const, EMPTY, { shape: 'view-1' })

/** DiskBar's heavy-use limits, for the red line under a session (DiskBar decides the notices). */
const HEAVY = { cpu: 200, mem: 5 * 2 ** 30, out: 2 * 2 ** 30, writes: 30e6 }
const LEFTOVER_MEM = 100 * 2 ** 20
const LEFTOVER_CPU = 10

type Dollar = EngineInterface

// Module state: which binary worked, and whether a refresh is in flight.
let binary: string | undefined
let refreshing = false
/** The app icons are read once per load. */
let iconsLoaded = false
/** This session's id: DiskBar hands its message queue to this mod as courier. */
let selfId: string | undefined

async function runDiskBar($: Dollar, args: string[], timeoutMs = 120_000) {
  const candidates = binary ? [binary] : BINARIES
  let lastError = 'AI Slope was not found'
  for (const bin of candidates) {
    try {
      const out = await $.process.run([bin, ...args], { timeoutMs })
      if (out.exitCode === 0) {
        binary = bin
        return out.stdout
      }
      lastError = out.stderr.trim() || `exit code ${out.exitCode}`
    } catch (err) {
      lastError = String(err)
    }
  }
  binary = undefined
  throw new Error(lastError)
}

let usageAt = -Infinity

/** Token use, costs and limits (`diskbar --usage-json`), at most once a minute. */
async function refreshUsage($: Dollar, force = false) {
  const now = await $.clock.now()
  if (!force && now - usageAt < USAGE_MS) return
  usageAt = now
  const usage = JSON.parse(await runDiskBar($, ['--usage-json'], 60_000)) as UsageInfo
  await update($, view, v => ({ ...v, usage }))
}

/** Last limits passed to DiskBar, and when. */
let sentLimits = ''
let sentLimitsAt = 0

/**
 * Hands Claude's plan limits (5-hour, weekly) to DiskBar, which keeps a
 * history for the pace. Only when they change, or every 2 minutes.
 */
async function pushLimits($: Dollar, rateLimits?: { kind: string; percentUsed: number; resetsAt?: string }[]) {
  const limits = rateLimits ?? (await $.session.usage()).rateLimits
  if (!limits.length) return
  const json = JSON.stringify(limits.map(l => ({ kind: l.kind, percentUsed: l.percentUsed, resetsAt: l.resetsAt })))
  const now = await $.clock.now()
  if (json === sentLimits && now - sentLimitsAt < 120_000) return
  sentLimits = json
  sentLimitsAt = now
  await runDiskBar($, ['--claude-limits', json])
}

async function refresh($: Dollar) {
  if (refreshing) return
  refreshing = true
  try {
    selfId ??= await $.session.id()
    const text = await runDiskBar($, ['--json', '--sample-ms', '1000', '--courier', selfId])
    const report = JSON.parse(text) as Report
    const now = await $.clock.now()
    if (!iconsLoaded) {
      iconsLoaded = true
      const icons = JSON.parse(await runDiskBar($, ['--icons-json'], 20_000).catch(() => '{}')) as Record<string, string>
      await update($, view, v => ({ ...v, icons }))
    }
    await update($, view, v => ({ ...v, report, error: null, updatedAt: now }))
    // Only to sessions this very report lists: a queue entry naming any
    // other session id is not delivered.
    const known = new Set(report.sessions.map(x => x.cliId).filter((x): x is string => !!x))
    await deliver($, (report.notices?.outbox ?? []).filter(n => known.has(n.cliId)), now)
    await pushLimits($).catch(() => undefined)
    await refreshUsage($).catch(() => undefined)
  } catch (err) {
    await update($, view, v => ({ ...v, error: `Couldn't read sessions: ${String(err)}` }))
  } finally {
    refreshing = false
  }
}

function targetsOf(procs: Proc[]): StopTarget[] {
  return procs.map(p => ({
    pid: p.pid,
    start: p.start,
    label: p.command || p.name,
    mem: p.mem,
    age: p.age,
  }))
}

function inUse(s: Session) {
  return s.pid !== null && (s.idleMs ?? 0) < ACTIVE_MS
}

async function stop($: Dollar, c: Confirm) {
  const ids = c.targets.map(t => `${t.pid}:${t.start}`)
  const force = c.kind === 'force'
  await update($, view, v => ({ ...v, confirm: null, notice: force ? 'Force stopping…' : 'Asking to quit…' }))
  try {
    const sent = JSON.parse(await runDiskBar($, ['--stop', ...(force ? ['--force'] : []), ...ids])) as {
      pid: number
      sent: boolean
    }[]
    const n = sent.filter(s => s.sent).length
    await update($, view, v => ({
      ...v,
      notice: force ? `Force stopped ${plural(n, 'process', 'processes')}.` : `Asked ${plural(n, 'process', 'processes')} to quit.`,
    }))
    if (!force && n > 0) {
      $.clock.after(GRACE_MS, () => void checkSurvivors($, c))
    } else {
      void refresh($)
    }
  } catch (err) {
    await update($, view, v => ({ ...v, notice: `Couldn't stop: ${String(err)}` }))
  }
}

/** After the grace period: offers to force what ignored the quit request. */
async function checkSurvivors($: Dollar, c: Confirm) {
  try {
    const ids = c.targets.map(t => `${t.pid}:${t.start}`)
    const alive = JSON.parse(await runDiskBar($, ['--alive', ...ids])) as { pid: number; alive: boolean }[]
    const left = c.targets.filter(t => alive.some(a => a.pid === t.pid && a.alive))
    await update($, view, v => ({
      ...v,
      confirm: left.length > 0 ? { ...c, kind: 'force' as const, targets: left } : v.confirm,
      notice:
        left.length > 0
          ? null
          : `Stopped ${plural(c.targets.length, 'process', 'processes')}.`,
    }))
  } finally {
    void refresh($)
  }
}

// ---------------------------------------------------------------- notices to sessions

/** Delivers what DiskBar queued (only Claude can put a message into a session) and reports back. */
async function deliver($: Dollar, outbox: Notice[], now: number) {
  for (const n of outbox) {
    let delivered = false
    let reason: string | null = null
    try {
      const r = await $.session.send({ to: { sessionId: n.cliId }, text: n.text })
      delivered = r.isDelivered
      reason = r.isDelivered ? null : r.reason
    } catch (err) {
      reason = String(err)
    }
    try {
      await runDiskBar($, ['--delivered', n.cliId, n.kind, delivered ? '1' : '0', reason ?? ''], 20_000)
    } catch {
      // DiskBar drops undelivered notices after a while; nothing else to do.
    }
    const sent: Sent = { at: now, kind: n.kind, key: n.key, delivered, reason, title: n.title }
    await update($, view, v =>
      v.report?.notices
        ? {
            ...v,
            report: {
              ...v.report,
              notices: {
                ...v.report.notices,
                outbox: v.report.notices.outbox.filter(q => !(q.cliId === n.cliId && q.kind === n.kind)),
                sent: { ...v.report.notices.sent, [`${n.cliId}:${n.kind}`]: sent },
              },
            },
          }
        : v,
    )
    if (delivered) {
      $.ui.toast(`Told “${n.title}” about ${n.kind === 'heavy' ? 'its heavy resource use' : 'processes it left running'}`)
    }
  }
}

/** Detached processes worth mentioning, or zombies: what DiskBar would tell the session. */
function hasLeftovers(s: Session) {
  return (s.zombies?.length ?? 0) > 0 || s.procs.some(p => p.detached && (p.mem >= LEFTOVER_MEM || p.cpu >= LEFTOVER_CPU))
}

/** Which heavy-use limits a session is over right now. */
function heavyOf(s: Session): string[] {
  return [
    s.cpu >= HEAVY.cpu ? `CPU ${pct(s.cpu)} (${cores(s.cpu)} cores)` : '',
    s.mem >= HEAVY.mem ? `${mem(s.mem)} RAM` : '',
    s.out >= HEAVY.out ? `${mem(s.out)} out of RAM` : '',
    s.writes >= HEAVY.writes ? `writing ${disk(s.writes)}/s` : '',
  ].filter(Boolean)
}

/** The Tell session button: DiskBar queues it, the refresh delivers it. */
async function tellNow($: Dollar, cliId: string) {
  try {
    await runDiskBar($, ['--notify', cliId], 60_000)
  } finally {
    await refresh($)
  }
}

async function setAuto($: Dollar, on: boolean) {
  try {
    await runDiskBar($, ['--notify-auto', on ? 'on' : 'off'], 20_000)
  } finally {
    await refresh($)
  }
}

function usd(x: number) {
  return x >= 1000 ? `$${Math.round(x).toLocaleString('en-US')}` : `$${x.toFixed(2)}`
}
function tokens(n: number) {
  return n >= 1e9 ? `${(n / 1e9).toFixed(1)}B` : n >= 1e6 ? `${(n / 1e6).toFixed(1)}M` : n >= 1e3 ? `${Math.round(n / 1e3)}K` : `${n}`
}
function windowLabel(kind: string) {
  if (kind === 'five_hour') return '5-hour'
  if (kind === 'seven_day') return 'weekly'
  if (kind.startsWith('seven_day_')) return `${kind.slice(10)} weekly`
  return kind.replace(/_/g, ' ')
}
function resetIn(at: number, nowSecs: number) {
  if (!at || at <= nowSecs) return ''
  const left = at - nowSecs
  return left < 86_400
    ? ` · resets in ${Math.floor(left / 3600)}h ${Math.floor((left / 60) % 60)}m`
    : ` · resets in ${Math.floor(left / 86_400)}d`
}
function limitColor(p: number): 'warning' | 'error' | undefined {
  return p >= 90 ? 'error' : p >= 70 ? 'warning' : undefined
}

function ago(ms: number) {
  const m = Math.max(0, ms) / 60_000
  if (m < 1) return 'just now'
  if (m < 60) return `${Math.round(m)}m ago`
  return `${Math.round(m / 60)}h ago`
}

/** Each tool's tightest plan limit, as the share left. */
function planRows(u: UsageInfo | null | undefined, nowMs: number): { tool: string; name: string; left: number; caption: string }[] {
  if (!u) return []
  const nowSecs = Math.floor(nowMs / 1000)
  const out: { tool: string; name: string; left: number; caption: string }[] = []
  const live = u.claudeLimits.windows.filter(w => !w.resetsAt || w.resetsAt > nowSecs)
  if (live.length) {
    const w = live.reduce((a, b) => (b.percent > a.percent ? b : a))
    out.push({ tool: 'Claude', name: 'Claude Code', left: 100 - w.percent, caption: `${cap(windowLabel(w.kind))}${resetIn(w.resetsAt, nowSecs)}` })
  }
  const cx = u.usage.codexLimits?.primary
  if (cx) {
    const days = Math.round(cx.windowMinutes / 1440)
    out.push({ tool: 'ChatGPT', name: 'Codex', left: 100 - cx.usedPercent, caption: `${days >= 1 ? `${days}-day` : `${Math.round(cx.windowMinutes / 60)}-hour`}${resetIn(cx.resetsAt, nowSecs)}` })
  }
  const aq = u.usage.antigravityQuota?.quotas ?? []
  if (aq.length) {
    const q = aq.reduce((a, b) => (b.leftPercent < a.leftPercent ? b : a))
    const win = q.window === '5h' ? ' 5-hour' : q.window ? ` ${q.window}` : ''
    out.push({ tool: 'Antigravity', name: 'Antigravity', left: q.leftPercent, caption: `${q.family}${win}${q.leftPercent >= 100 ? ' · not started' : resetIn(q.resetsAt, nowSecs)}` })
  }
  return out
}

/** Today's tokens across the tools, and what they'd cost at API prices. */
function tokenLine(u: UsageInfo | null | undefined): string {
  if (!u) return ''
  const all = [u.usage.claude.today, u.usage.codex.today, u.usage.antigravity?.today].filter((t): t is NonNullable<typeof t> => !!t)
  const n = all.reduce((a, t) => a + t.input + t.output + t.cacheWrite + t.cacheRead, 0)
  const cost = all.reduce((a, t) => a + t.cost, 0)
  return `${tokens(n)} tokens today · ${usd(cost)} at API prices`
}

/** API keys: credit left or this month's spend. */
function apiLines(u: UsageInfo | null | undefined): { text: string; color?: 'warning' }[] {
  return (u?.apiKeys ?? []).map(k => {
    const name = k.provider === 'openrouter' ? 'OpenRouter' : k.provider === 'openai' ? 'OpenAI' : 'Anthropic'
    if (k.error) return { text: `${name}: couldn't read (${k.error})`, color: 'warning' as const }
    if (k.credits !== null && k.spent !== null) return { text: `${name}: ${usd(k.credits - k.spent)} credit left` }
    return { text: `${name}: ${usd(k.spent ?? 0)} this month${k.limit ? ` of ${usd(k.limit)}` : ''}` }
  })
}

function cap(s: string) {
  return s.charAt(0).toUpperCase() + s.slice(1)
}

/** The group a tool or app belongs to: `Claude`, `ChatGPT`, `Antigravity`, `Gemini CLI`. */
function group(tool: string) {
  if (tool === 'Codex' || tool.startsWith('ChatGPT')) return 'ChatGPT'
  if (tool.startsWith('Antigravity')) return 'Antigravity'
  if (tool === '' || tool.startsWith('Claude')) return 'Claude'
  return tool
}

/** Memory: MB below 1 GB, so small processes don't read "0.0 GB". */
function size(bytes: number) {
  return bytes < 2 ** 30 ? `${Math.round(bytes / 2 ** 20)} MB` : mem(bytes)
}

/** `last used 3d ago`. */
function lastUsed(ms: number | null) {
  if (ms === null) return ''
  const h = ms / 3_600_000
  return h < 1 ? 'used just now' : h < 48 ? `last used ${Math.round(h)}h ago` : `last used ${Math.round(h / 24)}d ago`
}

// ---------------------------------------------------------------- formatting

function plural(n: number, one: string, many: string) {
  return `${n} ${n === 1 ? one : many}`
}
/** RAM and swap, binary units as Activity Monitor shows them. */
function mem(bytes: number) {
  return `${(bytes / 2 ** 30).toFixed(1)} GB`
}
/** Disk, decimal units as Finder shows them. */
function disk(bytes: number) {
  return bytes < 1e9 ? `${Math.round(bytes / 1e6)} MB` : `${(bytes / 1e9).toFixed(1)} GB`
}
function pct(cpu: number) {
  return `${Math.round(cpu)}%`
}
function cores(cpu: number) {
  return (cpu / 100).toFixed(1)
}
function age(secs: number) {
  if (secs < 60) return `${secs}s`
  if (secs < 3600) return `${Math.floor(secs / 60)}m`
  if (secs < 172_800) return `${Math.floor(secs / 3600)}h`
  return `${Math.floor(secs / 86_400)}d`
}
function idle(ms: number | null) {
  if (ms === null) return ''
  const m = ms / 60_000
  if (m < 5) return 'active now'
  if (m < 60) return `idle ${Math.round(m)}m`
  if (m < 2880) return `idle ${Math.round(m / 60)}h`
  return `idle ${Math.round(m / 1440)}d`
}
function cpuColor(cpu: number) {
  return cpu >= 200 ? 'error' : cpu >= 80 ? 'warning' : undefined
}
function memColor(bytes: number) {
  return bytes >= 4 * 2 ** 30 ? 'error' : bytes >= 2 ** 30 ? 'warning' : undefined
}
function sortValue(s: Session, key: SortKey) {
  return key === 'mem' ? s.mem : key === 'disk' ? (s.disk?.total ?? 0) : s.cpu
}

/** The warning under a session, and what its Stop button would stop. */
function flagOf(s: Session): { text: string; color: 'error' | 'warning'; procs?: Proc[]; verb?: string } | null {
  if (s.ended) {
    return {
      text: `Session ended · ${s.procs.length} left running · ${mem(s.mem)}`,
      color: 'error',
      procs: s.procs,
      verb: 'Stop all',
    }
  }
  const detached = s.procs.filter(p => p.detached)
  const detMem = detached.reduce((a, p) => a + p.mem, 0)
  if (detached.length > 0 && detMem > 200 * 2 ** 20) {
    return { text: `${detached.length} detached · ${mem(detMem)}`, color: 'warning', procs: detached, verb: 'Stop detached' }
  }
  if ((s.cpu > 20 || s.mem > 512 * 2 ** 20) && (s.idleMs ?? 0) > IDLE_FLAG_MS) {
    return { text: `${idle(s.idleMs).replace('idle ', 'No activity for ')}, still using resources`, color: 'warning' }
  }
  return null
}

// ---------------------------------------------------------------- hooks

export const register: Register = on => {
  on('session.start', async ($, e, next) => {
    await $.command.register({
      name: 'session-resources',
      description: 'Show CPU, RAM, disk and leftover processes of every Claude session',
    })
    void $.ui.open({ id: PANE, title: TITLE })
    void refresh($)
    $.clock.every(REFRESH_MS, () => void refresh($))
    return next(e)
  })

  // A limit window moved a point: pass it on right away.
  on('session.measure', async ($, e, next) => {
    if (e.changed.includes('rateLimits')) await pushLimits($, e.rateLimits).catch(() => undefined)
    return next(e)
  })

  on('command.run', { command: 'session-resources' }, async $ => {
    await $.ui.open({ id: PANE, title: TITLE })
    void refresh($)
    return { text: 'Claude sessions pane opened.' }
  })

  on('ui.render', { component: 'Pane', requestId: PANE }, async ($, e) => {
    const ui = $.ui.resolve(e)
    const { Box, Text, Button } = ui
    const Svg = 'Svg' in ui ? ui.Svg : undefined
    const Progress = 'Progress' in ui ? ui.Progress : undefined
    const v = await read($, view)
    const notices = v.report?.notices
    const r = v.report
    const icons = v.icons ?? {}

    /** A tool's own app icon, or a dot where it can't be drawn. */
    const icon = (tool: string, size = 20) => {
      const png = icons[group(tool)]
      return Svg && png ? (
        <Svg
          source={`<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 20 20"><image href="data:image/png;base64,${png}" width="20" height="20"/></svg>`}
          alt={group(tool)}
          width={size}
          height={size}
        />
      ) : (
        <Text dimColor>●</Text>
      )
    }
    const setSort = (sort: SortKey) => () => void update($, view, x => ({ ...x, sort }))
    const setFilter = (filter: string) => () => void update($, view, x => ({ ...x, filter }))
    const toggle = (id: string) => () =>
      void update($, view, x => ({
        ...x,
        expanded: x.expanded.includes(id) ? x.expanded.filter(i => i !== id) : [...x.expanded, id],
      }))
    const ask = (title: string, active: boolean, procs: Proc[]) => () =>
      void update($, view, x => ({
        ...x,
        notice: null,
        confirm: { kind: 'stop' as const, session: title, inUse: active, targets: targetsOf(procs) },
      }))

    if (!r) {
      return (
        <Box flexDirection="column" gap="sm">
          <Text dimColor>{v.error ?? 'Measuring sessions…'}</Text>
          <Button label="Refresh" onPress={() => void refresh($)} />
        </Box>
      )
    }

    const others = r.otherTools ?? []
    const engines = others.filter(o => o.pid !== null)
    const apps = others.filter(o => o.pid === null)
    const chats = r.codexChats ?? []
    const want = v.filter ?? ''
    const shown = (g: string) => !want || want === g

    // Memory per tool, for the headline and the tool rows.
    const claudeMem = r.mem
    const toolMem = (g: string) => others.filter(o => group(o.tool) === g).reduce((a, o) => a + o.mem, 0)
    const live = r.sessions.filter(s => s.pid !== null).length
    const tools = [
      { name: 'Claude', mem: claudeMem, what: `${live} open` },
      ...(['ChatGPT', 'Antigravity', 'Gemini CLI'] as const)
        .filter(g => others.some(o => group(o.tool) === g))
        .map(g => ({
          name: g,
          mem: toolMem(g),
          what: g === 'ChatGPT' && chats.length ? `${chats.length} chats` : `${engines.filter(o => group(o.tool) === g).length} open`,
        })),
    ]
    const total = tools.reduce((a, t) => a + t.mem, 0)

    // Problems: processes left by sessions that ended.
    const leftovers = r.sessions.filter(s => s.ended).flatMap(s => s.procs)
    const detached = r.sessions.filter(s => !s.ended).flatMap(s => s.procs.filter(p => p.detached))
    const detMem = detached.reduce((a, p) => a + p.mem, 0)
    const problems = [
      leftovers.length ? `${plural(leftovers.length, 'process is', 'processes are')} still running from sessions that ended, using ${size(leftovers.reduce((a, p) => a + p.mem, 0))}` : '',
      detMem > 512 * 2 ** 20 ? `${plural(detached.length, 'process runs', 'processes run')} outside their sessions, using ${size(detMem)}` : '',
      r.zombies > 0 ? plural(r.zombies, 'zombie process', 'zombie processes') : '',
    ].filter(Boolean)

    const c = v.confirm
    const cMem = c ? c.targets.reduce((a, t) => a + t.mem, 0) : 0
    const byKey = <T extends { cpu: number; mem: number }>(list: T[], disk: (x: T) => number) =>
      [...list].sort((a, b) =>
        v.sort === 'mem' ? b.mem - a.mem : v.sort === 'disk' ? disk(b) - disk(a) : b.cpu - a.cpu,
      )
    const claudeActive = byKey(
      r.sessions.filter(s => shown('Claude') && (s.ended || s.idleMs === null || (s.idleMs ?? 0) < ACTIVE_MS)),
      s => s.disk?.total ?? 0,
    )
    const claudeIdle = byKey(
      r.sessions.filter(s => shown('Claude') && !s.ended && s.idleMs !== null && s.idleMs >= ACTIVE_MS),
      s => s.disk?.total ?? 0,
    )
    const otherActive = byKey(engines.filter(o => shown(group(o.tool))), () => 0)
    const appRows = [
      ...(shown('Claude') ? [{ id: 'app', tool: 'Claude', title: 'Claude app', mem: r.app.mem, count: r.app.count }] : []),
      ...apps.filter(a => shown(group(a.tool))).map(a => ({ id: a.id, tool: a.tool, title: a.title, mem: a.mem, count: a.procs.length })),
    ].sort((a, b) => b.mem - a.mem)

    /** A process inside an opened row: its command, memory and a Stop link. */
    const procRow = (p: Proc, own: boolean, title: string, active: boolean) => (
      <Box key={`p-${p.pid}-${p.start}`} flexDirection="row" justifyContent="space-between" alignItems="center" gap="sm">
        <Text mono size="caption" dimColor={!p.detached} color={p.detached ? 'warning' : undefined} wrap="truncate-end">
          {own ? `${p.name} · the session itself` : p.command || p.name}
          {p.detached ? ' · detached' : ''}
        </Text>
        <Box flexDirection="row" gap="sm" alignItems="center">
          <Text size="caption" dimColor tabular>
            {size(p.mem)}
          </Text>
          {!own && (
            <Button key={`k-${p.pid}-${p.start}`} plain onPress={ask(title, active, [p])}>
              Stop
            </Button>
          )}
        </Box>
      </Box>
    )

    /** One running session, Claude's or another tool's. */
    const sessionRow = (row: { id: string; tool: string; title: string; sub: string; mem: number; cpu: number; procs: Proc[]; pid: number | null; flag?: ReturnType<typeof flagOf>; s?: Session }) => {
      const open = v.expanded.includes(row.id)
      const active = row.s ? inUse(row.s) : true
      const over = row.s ? heavyOf(row.s) : []
      const s = row.s
      const canNotify = !!s && s.pid !== null && !!s.cliId && (over.length > 0 || hasLeftovers(s))
      const notes = s?.cliId
        ? (['leftovers', 'heavy'] as const).map(k => notices?.sent[`${s.cliId}:${k}`]).filter((x): x is Sent => !!x)
        : []
      return (
        <Box key={`s-${row.id}`} flexDirection="column" gap="xs" paddingY="xs" paddingX={open ? 'sm' : 0} backgroundColor={open ? 'rgba(127,127,127,0.08)' : undefined} borderStyle={open ? 'round' : undefined} borderColor={open ? 'subtle' : undefined}>
          <Box flexDirection="row" alignItems="center" gap="sm" justifyContent="space-between">
            <Box flexDirection="row" alignItems="center" gap="sm" flexShrink={1}>
              {icon(row.tool, 22)}
              <Box flexDirection="column" flexShrink={1}>
                <Button key={`t-${row.id}`} plain onPress={toggle(row.id)}>
                  {`${row.title}  ${open ? '⌄' : '›'}`}
                </Button>
                <Text dimColor size="caption" wrap="truncate-end">
                  {row.sub}
                </Text>
              </Box>
            </Box>
            <Text tabular color={memColor(row.mem)}>
              {size(row.mem)}
            </Text>
          </Box>
          {row.flag && (
            <Box flexDirection="row" gap="sm" alignItems="center">
              <Text color={row.flag.color} size="caption">
                {row.flag.text}
              </Text>
              {row.flag.procs && (
                <Button key={`g-${row.id}`} plain onPress={ask(row.title, active, row.flag.procs)}>
                  {`${row.flag.verb} ${row.flag.procs.length}…`}
                </Button>
              )}
            </Box>
          )}
          {(over.length > 0 || (s?.zombies?.length ?? 0) > 0) && (
            <Text color="error" size="caption">
              {[over.length > 0 ? `Heavy use: ${over.join(' · ')}` : '', s?.zombies?.length ? plural(s.zombies.length, 'zombie', 'zombies') : '']
                .filter(Boolean)
                .join(' · ')}
            </Text>
          )}
          {(canNotify || notes.length > 0) && (
            <Box flexDirection="row" gap="sm" alignItems="center">
              {notes.map(n => (
                <Text dimColor={n.delivered} color={n.delivered ? undefined : 'warning'} size="caption">
                  {n.delivered
                    ? `Told ${ago(v.updatedAt - n.at)} (${n.kind === 'heavy' ? 'heavy use' : 'left running'})${s?.reminders?.[n.kind] ? ` · ${s.reminders[n.kind]}` : ''}`
                    : `Couldn't tell it: ${n.reason ?? 'unknown'}`}
                </Text>
              ))}
              {canNotify && s?.cliId && (
                <Button key={`n-${row.id}`} plain onPress={() => void tellNow($, s.cliId as string)}>
                  Tell session
                </Button>
              )}
            </Box>
          )}
          {open && (
            <Box flexDirection="column" gap="xs" paddingLeft="lg">
              <Text dimColor size="caption">
                {[`CPU ${pct(row.cpu)}`, plural(row.procs.length, 'process', 'processes'), s?.disk ? `${disk(s.disk.total)} on disk` : '', row.pid !== null ? `pid ${row.pid}` : '']
                  .filter(Boolean)
                  .join(' · ')}
              </Text>
              {row.procs.slice(0, MAX_PROC_ROWS).map(p => procRow(p, p.pid === row.pid, row.title, active))}
              {row.procs.length > MAX_PROC_ROWS && (
                <Text dimColor size="caption">
                  + {row.procs.length - MAX_PROC_ROWS} more processes
                </Text>
              )}
            </Box>
          )}
        </Box>
      )
    }
    const claudeRow = (s: Session) =>
      sessionRow({
        id: s.id,
        tool: 'Claude',
        title: s.title,
        sub: [idle(s.idleMs), s.project, s.model].filter(Boolean).join(' · '),
        mem: s.mem,
        cpu: s.cpu,
        procs: s.procs,
        pid: s.pid,
        flag: flagOf(s),
        s,
      })
    const otherRow = (o: OtherTool) =>
      sessionRow({ id: o.id, tool: o.tool, title: o.title, sub: o.project, mem: o.mem, cpu: o.cpu, procs: o.procs, pid: o.pid })
    const section = (title: string) => (
      <Text size="caption" dimColor weight="medium">
        {title}
      </Text>
    )
    const plans = planRows(v.usage, v.updatedAt)
    const nowMs = await $.clock.now()

    return (
      <Box flexDirection="column" gap="md">
        <Box flexDirection="column">
          <Text size="title" weight="semibold">
            {size(total)}
          </Text>
          <Text dimColor size="footnote">
            memory used by AI tools
          </Text>
        </Box>

        <Box flexDirection="column" gap="xs">
          {tools.map(t => (
            <Box key={`tool-${t.name}`} flexDirection="row" justifyContent="space-between" alignItems="center" paddingY="xs">
              <Box flexDirection="row" gap="sm" alignItems="center">
                {icon(t.name)}
                <Text>{t.name}</Text>
              </Box>
              <Text dimColor size="footnote">
                {t.what} · {size(t.mem)}
              </Text>
            </Box>
          ))}
        </Box>

        {problems.length > 0 && (
          <Box flexDirection="row" justifyContent="space-between" alignItems="center" gap="sm" padding="sm" borderStyle="round" borderColor="warning" backgroundColor="rgba(255,204,0,0.16)">
            <Text color="warning" size="footnote">
              {problems.join(' · ')}
            </Text>
            {leftovers.length > 0 && (
              <Button key="stop-leftovers" plain onPress={ask('sessions that ended', false, leftovers)}>
                Stop them…
              </Button>
            )}
          </Box>
        )}

        {c && (
          <Box key="confirm" flexDirection="column" borderStyle="round" borderColor={c.kind === 'force' ? 'error' : 'warning'} padding="sm" gap="sm">
            <Text weight="semibold">
              {c.kind === 'force'
                ? `${plural(c.targets.length, "process didn't", "processes didn't")} quit`
                : `Stop ${plural(c.targets.length, 'process', 'processes')}?`}
            </Text>
            <Text dimColor size="footnote">
              From “{c.session}” · {size(cMem)} in use
            </Text>
            <Box flexDirection="column">
              {c.targets.slice(0, 8).map(t => (
                <Text mono size="caption" wrap="truncate-end">
                  {t.label} · {size(t.mem)}
                </Text>
              ))}
              {c.targets.length > 8 && <Text dimColor>+ {c.targets.length - 8} more</Text>}
            </Box>
            {c.kind === 'stop' && c.inUse && (
              <Text color="warning" size="footnote">
                This session was active in the last 15 minutes and may still be using {c.targets.length === 1 ? 'it' : 'them'}.
              </Text>
            )}
            <Text dimColor size="caption">
              {c.kind === 'force'
                ? 'Force stopping ends them at once; unsaved work in them is lost.'
                : "They're asked to quit normally; if any keep running, you'll be asked whether to force them."}
            </Text>
            <Box flexDirection="row" gap="sm">
              <Button key="confirm-yes" variant="primary" onPress={() => void stop($, c)}>
                {c.kind === 'force' ? 'Force stop' : c.targets.length === 1 ? 'Stop' : `Stop ${c.targets.length}`}
              </Button>
              <Button key="confirm-no" onPress={() => void update($, view, x => ({ ...x, confirm: null }))}>
                {c.kind === 'force' ? 'Leave running' : 'Cancel'}
              </Button>
            </Box>
          </Box>
        )}
        {v.notice && <Text color="success" size="footnote">{v.notice}</Text>}

        <Box flexDirection="row" gap="xs" flexWrap="wrap" alignItems="center">
          {[{ name: 'All', g: '' }, ...tools.map(t => ({ name: `${t.name} ${t.name === 'ChatGPT' && chats.length ? chats.length : t.name === 'Claude' ? live : engines.filter(o => group(o.tool) === t.name).length}`, g: t.name }))].map(f => (
            <Button key={`f-${f.g || 'all'}`} variant={want === f.g ? 'primary' : 'secondary'} onPress={setFilter(f.g)}>
              {f.name}
            </Button>
          ))}
        </Box>
        <Box flexDirection="row" gap="sm" alignItems="center">
          <Text dimColor size="caption">
            Sort by
          </Text>
          {(['mem', 'cpu', 'disk'] as const).map(k => (
            <Button key={`sort-${k}`} plain dimColor={v.sort !== k} onPress={setSort(k)}>
              {k === 'cpu' ? 'CPU' : k === 'mem' ? 'Memory' : 'Disk'}
            </Button>
          ))}
        </Box>

        {(claudeActive.length > 0 || otherActive.length > 0) && (
          <Box flexDirection="column" gap="xs">
            {section('Active now')}
            {claudeActive.map(claudeRow)}
            {otherActive.map(otherRow)}
          </Box>
        )}
        {claudeIdle.length > 0 && (
          <Box flexDirection="column" gap="xs">
            {section(`Open but idle · ${claudeIdle.length}`)}
            {claudeIdle.map(claudeRow)}
          </Box>
        )}
        {appRows.length > 0 && (
          <Box flexDirection="column" gap="xs">
            {section('Apps')}
            {appRows.map(a => (
              <Box key={`app-${a.id}`} flexDirection="row" justifyContent="space-between" alignItems="center" paddingY="xs">
                <Box flexDirection="row" gap="sm" alignItems="center">
                  {icon(a.tool, 22)}
                  <Box flexDirection="column">
                    <Text>{a.title}</Text>
                    <Text dimColor size="caption">
                      windows, renderers and helpers · {plural(a.count, 'process', 'processes')}
                    </Text>
                  </Box>
                </Box>
                <Text tabular color={memColor(a.mem)}>
                  {size(a.mem)}
                </Text>
              </Box>
            ))}
          </Box>
        )}
        {want === 'ChatGPT' && chats.length > 0 && (
          <Box flexDirection="column" gap="xs">
            {section(`Chats · ${chats.length} · they share the one Codex process`)}
            {chats.map(ch => (
              <Box key={`chat-${ch.id}`} flexDirection="row" justifyContent="space-between" alignItems="center">
                <Box flexDirection="row" gap="sm" alignItems="center" flexShrink={1}>
                  {icon('ChatGPT', 18)}
                  <Box flexDirection="column" flexShrink={1}>
                    <Text wrap="truncate-end">{ch.title}</Text>
                    <Text dimColor size="caption">
                      {[lastUsed(ch.idleMs), ch.model].filter(Boolean).join(' · ')}
                    </Text>
                  </Box>
                </Box>
                <Text dimColor size="footnote" tabular>
                  {ch.disk ? disk(ch.disk.total) : ''}
                </Text>
              </Box>
            ))}
          </Box>
        )}

        {v.usage && (
          <Box flexDirection="column" gap="sm">
            {section('Tokenomics')}
            <Text size="footnote">{tokenLine(v.usage)}</Text>
            {apiLines(v.usage).map(l => (
              <Text size="footnote" dimColor={!l.color} color={l.color}>
                {l.text}
              </Text>
            ))}
          </Box>
        )}
        {plans.length > 0 && (
          <Box flexDirection="column" gap="sm">
            {section('Left in your plans')}
            {plans.map(p =>
              Progress ? (
                <Box key={`plan-${p.tool}`} flexDirection="column" gap="xs">
                  <Box flexDirection="row" gap="sm" alignItems="center">
                    {icon(p.tool, 18)}
                    <Progress label={p.name} value={p.left} max={100} valueText={`${Math.round(p.left)}%`} color={p.left < 25 ? 'error' : p.left < 50 ? 'warning' : 'success'} />
                  </Box>
                  <Text dimColor size="caption">
                    {p.caption}
                  </Text>
                </Box>
              ) : (
                <Text key={`plan-${p.tool}`} size="footnote">
                  {p.name} {Math.round(p.left)}% left · {p.caption}
                </Text>
              ),
            )}
          </Box>
        )}

        <Box flexDirection="column" gap="xs">
          <Box flexDirection="row" gap="sm" alignItems="center">
            <Text dimColor size="caption">
              Tell Claude sessions about leftovers and heavy use
            </Text>
            <Button key="auto-notify" plain onPress={() => void setAuto($, !(notices?.auto ?? true))}>
              {(notices?.auto ?? true) ? 'On' : 'Off'}
            </Button>
          </Box>
          <Box flexDirection="row" justifyContent="space-between" alignItems="center">
            <Text dimColor size="caption">
              {r.disk.ready ? `Claude data ${disk(r.disk.all)} on disk · updated ${ago(nowMs - v.updatedAt)}` : 'Measuring folder sizes…'}
            </Text>
            <Button key="refresh" plain onPress={() => void refresh($)}>
              Refresh
            </Button>
          </Box>
        </Box>
      </Box>
    )
  })
}
