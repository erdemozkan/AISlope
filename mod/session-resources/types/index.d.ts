/** One process, as `diskbar --json` reports it. */
export type Proc = {
  pid: number
  /** Start time (Unix seconds): with the pid, identifies the process. */
  start: number
  /** Seconds since it started. */
  age: number
  name: string
  command: string
  /** Percent of one core. */
  cpu: number
  /** Memory footprint, bytes. */
  mem: number
  /** Footprint that is compressed or swapped out, bytes. */
  out: number
  /** Disk writes, bytes per second. */
  writes: number
  /** Started by the session but outside its process tree. */
  detached: boolean
}

export type Disk = { total: number; transcript: number; temp: number; workspace: number }

export type Session = {
  id: string
  title: string
  project: string
  model: string
  /** The session's own `claude` process; null once it has ended. */
  pid: number | null
  idleMs: number | null
  /** Ended, but processes it started are still running. */
  ended: boolean
  cpu: number
  mem: number
  out: number
  writes: number
  disk: Disk | null
  procs: Proc[]
  /** The Claude Code session id messages are addressed to; null when unknown. */
  cliId?: string | null
  /** Exited children its processes haven't reaped. */
  zombies?: Zombie[]
  /** How DiskBar is holding back reminders to this session, per kind; null = it isn't. */
  reminders?: { leftovers: string | null; heavy: string | null } | null
}

/** An exited process its parent hasn't reaped. */
export type Zombie = { pid: number; ppid: number; name: string; parent: string | null }

export type IdleSession = { title: string; project: string; idleMs: number | null; disk: Disk | null }

export type Report = {
  version: number
  cpu: number
  mem: number
  out: number
  app: { cpu: number; mem: number; count: number }
  zombies: number
  disk: {
    ready: boolean
    all: number
    listed: number
    archived: number
    archivedCount: number
    other: number
  }
  sessions: Session[]
  idle: IdleSession[]
  notices?: Notices
  /** Other AI tools' running engines and their apps (pid null for an app). */
  otherTools?: OtherTool[]
  /** Codex chats, newest first: no process of their own. */
  codexChats?: CodexChat[]
}

/** A Codex, Antigravity or Gemini CLI process tree, or one of their apps. */
export type OtherTool = {
  id: string
  /** `Codex`, `Antigravity`, `Gemini CLI`, `ChatGPT app`, `Antigravity app`. */
  tool: string
  title: string
  project: string
  pid: number | null
  cpu: number
  mem: number
  out: number
  procs: Proc[]
}

export type CodexChat = { id: string; title: string; project: string; model: string; idleMs: number | null; disk: Disk | null }

export type StopTarget = { pid: number; start: number; label: string; mem: number; age: number }

/** A stop waiting for the person's yes: a normal stop, or forcing survivors. */
export type Confirm = {
  kind: 'stop' | 'force'
  session: string
  /** The session was active in the last 15 minutes. */
  inUse: boolean
  targets: StopTarget[]
}

export type SortKey = 'cpu' | 'mem' | 'disk'

/** Token use and limits, as `diskbar --usage-json` reports them. */
export type UsageInfo = {
  usage: {
    ready: boolean
    claude: { today: Tally; days: [number, Tally][] }
    codex: { today: Tally; days: [number, Tally][] }
    /** Tokens only, from Antigravity's local records (absent from older DiskBar builds). */
    antigravity?: { today: Tally; days: [number, Tally][] }
    /** Antigravity's plan and quota per model family, from its local hub. */
    antigravityQuota?: { plan: string | null; quotas: { family: string; window?: string; leftPercent: number; resetsAt: number }[]; credits?: { ai: number | null; aiMinimum: number; prompt: number | null; flow: number | null }; asOf: number } | null
    codexLimits: { plan: string | null; primary: Limit | null; secondary: Limit | null; asOf: number } | null
    scannedAt: number
  }
  claudeLimits: { windows: { kind: string; percent: number; resetsAt: number }[]; asOf: number }
  apiKeys: { provider: string; spent: number | null; credits: number | null; limit: number | null; error: string | null }[]
}
export type Tally = { input: number; output: number; cacheWrite: number; cacheRead: number; requests: number; cost: number; unpriced: number }
export type Limit = { usedPercent: number; windowMinutes: number; resetsAt: number }

export type View = {
  /** Token use and limits; refreshed every minute. */
  usage?: UsageInfo | null
  report: Report | null
  error: string | null
  updatedAt: number
  sort: SortKey
  expanded: string[]
  confirm: Confirm | null
  notice: string | null
  /** Which tool's sessions to show: `` for all, `Claude`, `ChatGPT`, `Antigravity`. */
  filter?: string
  /** The tools' app icons, base64 PNG, from `diskbar --icons-json`. */
  icons?: Record<string, string>
}

/** What a notice to a session is about. */
export type AlertKind = 'leftovers' | 'heavy'

/** A message DiskBar queued for a session; this mod delivers it. */
export type Notice = { cliId: string; kind: AlertKind; key: string; title: string; text: string; queuedAt: number }

/** The latest notice of one kind to one session. */
export type Sent = { at: number; kind: AlertKind; key: string; delivered: boolean; reason: string | null; title: string }

/** DiskBar's notice state (`notices.json`), as `--json --courier` hands it over. */
export type Notices = {
  /** DiskBar queues notices on its own; off = only Tell session buttons. */
  auto: boolean
  courierAlive: boolean
  outbox: Notice[]
  /** By `<cli id>:<kind>`. */
  sent: Record<string, Sent>
}

declare module 'claude-code' {
  interface PluginState {
    'session-resources': { view: Shaped<View> }
  }
}
