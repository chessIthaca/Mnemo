import { atom, read, update } from 'claude-code'
import type { EngineInterface, Register } from 'claude-code'

import type {
  RebuildView,
  Summary,
  SummaryCommand,
  SummaryLead,
  SummaryLeadCheck,
  SummaryLastRun,
  SummaryWorker,
} from '../types'

const summary = atom({ plugin: 'mnemo-workers', key: 'summary' } as const, null)
const rebuild = atom({ plugin: 'mnemo-workers', key: 'rebuild' } as const, null)

/** Statuses in which a worker is doing work right now. */
const ACTIVE = new Set(['dispatching', 'working', 'fixing', 'merging'])
/** Blocked on the person's approval or answer: shown until answered. */
const BLOCKED = 'needs_you'
/** How long a finished worker stays in the band after its last activity. */
export const RECENT_MS = 2 * 60 * 1000
/** How many worker rows the band shows before "+N more". */
const MAX_ROWS = 6
const POLL_MS = 4000
/** How old the rebuild log may be and still show. */
const REBUILD_LIVE_MS = 30 * 60 * 1000
/** The most of the rebuild log's end the mod reads. */
const REBUILD_READ_BYTES = 64 * 1024
/** The band cuts the rebuild log's last line to this many characters. */
const REBUILD_BAND_CHARS = 80
/** A worker link's target; presses are answered here, never opened. */
const LINK = 'https://mnemo.invalid/worker/'
const MNEMO_TOOL = 'mcp__plugin_mnemo_mnemo__'

/** The summary JSON, or null for `{}`, bad output or no workers list. */
export function parseSummary(stdout: string): Summary | null {
  try {
    const value = JSON.parse(stdout.trim())
    return Array.isArray(value?.workers) ? (value as Summary) : null
  } catch {
    return null
  }
}

/** An agent worker whose agent asked and waits for the lead: blocked, not busy. */
function isWaitingOnLead(worker: SummaryWorker): boolean {
  return worker.agent_phase === 'waiting_on_lead'
}

export function isActive(worker: SummaryWorker): boolean {
  return ACTIVE.has(worker.status) && !isWaitingOnLead(worker)
}

/** When a worker was last active: the host's time, else when this session first saw it idle. */
const firstSeenIdle = new Map<string, number>()

function lastActivity(worker: SummaryWorker, now: number): number {
  if (typeof worker.last_activity_ms === 'number') return worker.last_activity_ms
  const key = `${worker.id}:${worker.status}`
  if (!firstSeenIdle.has(key)) firstSeenIdle.set(key, now)
  return firstSeenIdle.get(key)!
}

/**
 * The workers worth showing: active ones first, then the ones blocked on you,
 * then the ones that finished in the last two minutes.
 */
export function shownWorkers(value: Summary | null, now: number): SummaryWorker[] {
  if (!value) return []
  const active = value.workers.filter(isActive)
  const blocked = value.workers.filter(worker => worker.status === BLOCKED || isWaitingOnLead(worker))
  const recent = value.workers.filter(worker =>
    !isActive(worker)
    && worker.status !== BLOCKED
    && !isWaitingOnLead(worker)
    && worker.needs_you
    && now - lastActivity(worker, now) <= RECENT_MS,
  )
  return [...active, ...blocked, ...recent]
}

/** How many open plans wait on the lead: the host's full count, or its step list length on an older host. */
export function waitingPlans(lead?: SummaryLead): number {
  if (!lead) return 0
  return typeof lead.waiting_plans === 'number' ? lead.waiting_plans : lead.steps.length
}

/** Whether the summary carries lead work to show: a running check or a queued check; waiting plans alone are not activity. */
export function hasLeadActivity(lead?: SummaryLead): boolean {
  return !!lead && (lead.check != null || lead.queued > 0)
}

/** The summary cut down to the workers the band shows, or null when neither workers nor lead work show. */
export function bandSummary(value: Summary | null, now: number): Summary | null {
  if (!value) return null
  const workers = shownWorkers(value, now)
  if (workers.length === 0 && !hasLeadActivity(value.lead) && value.lead?.last == null) return null
  return { ...value, workers }
}

/** The status entry for the shown work: "Mnemo ▶2 ◆1", or nothing. */
export function statusText(value: Summary | null): string | undefined {
  const workers = value?.workers ?? []
  const lead = value?.lead
  const activeWorkers = workers.filter(isActive).length
  const active = activeWorkers + (lead?.check ? 1 : 0)
  const other = workers.length - activeWorkers
  if (active === 0 && other === 0) return undefined
  return `Mnemo ▶${active} ◆${other}`
}

/** Escapes Markdown characters so a title, header or command cannot form links or emphasis. */
function escapeMarkdown(text: string): string {
  return text.replace(/[\\`*_[\]]/g, char => `\\${char}`)
}

/** The run's label for its kind: a lead check, a merge check, a worker's check or a lead run. */
export function runLabel(kind: SummaryLeadCheck['kind'], workerIds: string[]): string {
  if (kind === 'train') return `Merge check (${workerIds.join(', ')})`
  if (kind === 'worker') return `Check ${workerIds[0] ?? ''}`
  if (kind === 'command') return 'Lead run'
  return 'Lead check'
}

/** The band's rows for the lead's own work: the running check and the queue note. */
export function leadRows(lead: SummaryLead | undefined, now: number): string[] {
  if (!lead) return []
  const rows: string[] = []
  const queuedNote = lead.queued > 0 ? ` · +${lead.queued} queued` : ''
  if (lead.check) {
    const check = lead.check
    const command = escapeMarkdown(check.command || 'starting')
    const number = check.kind !== 'command' && check.command_number != null
      ? ` (${check.command_number}/${check.commands})`
      : ''
    const tail = `${command}${number} ${elapsed(now - check.started_ms)}${queuedNote}`
    rows.push(`- ▶ ${runLabel(check.kind, check.worker_ids)} · ${tail}`)
  } else if (lead.queued > 0) {
    rows.push(`- ◆ ${lead.queued} check ${lead.queued === 1 ? 'run' : 'runs'} queued`)
  }
  return rows
}

export function elapsed(ms: number): string {
  const minutes = Math.floor(ms / 60000)
  if (minutes < 1) return `${Math.max(0, Math.floor(ms / 1000))}s`
  if (minutes < 60) return `${minutes}m`
  return `${Math.floor(minutes / 60)}h ${minutes % 60}m`
}

/** The band's markdown: the lead's rows first, then one line per worker (its name a link that opens it), then the waiting-plans line. */
export function bandMarkdown(workers: SummaryWorker[], lead?: SummaryLead, now = 0, rebuilding?: RebuildView | null): string {
  const rows = leadRows(lead, now)
  if (rebuilding && rebuilding.state === 'running') {
    const line = rebuilding.lastLine.length > REBUILD_BAND_CHARS
      ? `${rebuilding.lastLine.slice(0, REBUILD_BAND_CHARS - 1)}…`
      : rebuilding.lastLine
    rows.push(`- ▶ Mnemo rebuild · ${escapeMarkdown(line)}`)
  }
  rows.push(...workers.slice(0, MAX_ROWS).map(worker => {
    const glyph = isActive(worker) ? '▶' : '◆'
    const status = (worker.agent_phase || worker.status).replace(/_/g, ' ')
    const model = worker.model_short || worker.model || '?'
    return `- ${glyph} [${worker.name}](${LINK}${encodeURIComponent(worker.id)}) · ${model} · ${status} ${elapsed(worker.elapsed_ms)}`
  }))
  const more = workers.length - MAX_ROWS
  if (more > 0) rows.push(`- +${more} more`)
  const waiting = waitingPlans(lead)
  if (waiting > 0) rows.push(`- ◆ ${waiting} ${waiting === 1 ? 'plan' : 'plans'} waiting`)
  return rows.join('\n')
}

/** One finished command's glyph for its status: passed, failed, flaky or skipped. */
function commandGlyph(status: string): string {
  if (status === 'passed') return '✓'
  if (status === 'failed') return '✗'
  if (status === 'flaky') return '~'
  return '–'
}

/** One finished command's line: glyph, command and duration. */
function commandRow(command: SummaryCommand): string {
  const duration = command.duration_ms != null ? elapsed(command.duration_ms) : '—'
  return `${commandGlyph(command.status)} ${command.command} · ${duration}`
}

/** The pane's header for the running check: `▶ <label> · <command> (<n>/<m>) · <elapsed>`. */
function checkHeader(check: SummaryLeadCheck, now: number): string {
  const label = runLabel(check.kind, check.worker_ids)
  const command = check.command || 'starting'
  const number = check.kind !== 'command' && check.command_number != null
    ? ` (${check.command_number}/${check.commands})`
    : ''
  return `▶ ${label} · ${command}${number} · ${elapsed(now - check.started_ms)}`
}

/** The pane's header for the newest finished run. */
function lastHeader(run: SummaryLastRun, now: number): string {
  const glyph = run.result === 'passed' ? '✓' : '✗'
  const label = runLabel(run.kind, run.worker_ids)
  const count = run.commands.length
  const ago = elapsed(Math.max(0, now - run.finished_ms))
  return `${glyph} ${label} ${run.result} · ${count} ${count === 1 ? 'command' : 'commands'} · ${elapsed(run.duration_ms)} · ${ago} ago`
}

/** The pane's header for the rebuild log: running, done or failed. */
function rebuildHeader(view: RebuildView): string {
  if (view.state === 'done') return '✓ Mnemo rebuild done'
  if (view.state === 'failed') return '✗ Mnemo rebuild failed'
  return '▶ Mnemo rebuild'
}

/** One line of the output pane: its text and whether it is dimmed output. */
export type PaneLine = { text: string; dim: boolean }

/** The tail's last lines that fit in `room`, dimmed. */
function tailLines(tail: string | undefined, room: number): PaneLine[] {
  const lines = (tail ?? '').split(/\r?\n/).filter(line => line.trim() !== '')
  return lines.slice(-room).map(text => ({ text, dim: true }))
}

/** The pane's lines: the running run, else the rebuild log, else the last run, else nothing running. */
export function paneLines(
  value: Summary | null,
  rebuilding: RebuildView | null,
  now: number,
  rows: number,
): PaneLine[] {
  const lead = value?.lead
  if (lead?.check) {
    const check = lead.check
    const lines: PaneLine[] = [{ text: checkHeader(check, now), dim: false }]
    for (const command of check.finished ?? []) lines.push({ text: commandRow(command), dim: false })
    lines.push(...tailLines(check.output_tail, Math.max(5, rows - lines.length)))
    return lines
  }
  if (rebuilding) {
    const lines: PaneLine[] = [{ text: rebuildHeader(rebuilding), dim: false }]
    for (const text of rebuilding.lines.slice(-Math.max(5, rows - 1))) lines.push({ text, dim: true })
    return lines
  }
  if (lead?.last) {
    const run = lead.last
    const lines: PaneLine[] = [{ text: lastHeader(run, now), dim: false }]
    for (const command of run.commands) lines.push({ text: commandRow(command), dim: false })
    return lines
  }
  return [{ text: 'Nothing is running.', dim: true }]
}

export function workerIdFromLink(href: string): string | null {
  return href.startsWith(LINK) ? decodeURIComponent(href.slice(LINK.length)) : null
}

/** The helper Claude Code's mnemo plugin installs under ~/.mnemo/bin. */
async function helperPath($: EngineInterface): Promise<string> {
  const profile = await $.env.get('USERPROFILE')
  if (profile) return `${profile}\\.mnemo\\bin\\mnemo2-mcp.exe`
  const home = await $.env.get('HOME')
  return home ? `${home}/.mnemo/bin/mnemo2-mcp` : 'mnemo2-mcp'
}

/** The rebuild log `scripts/rebuild-mnemo2.mjs` writes while Mnemo is down. */
async function rebuildLogPath($: EngineInterface): Promise<string> {
  const profile = await $.env.get('USERPROFILE')
  if (profile) return `${profile}\\.mnemo\\logs\\rebuild-mnemo2.log`
  const home = await $.env.get('HOME')
  return home ? `${home}/.mnemo/logs/rebuild-mnemo2.log` : '.mnemo/logs/rebuild-mnemo2.log'
}

/** Whether the log's last line says the rebuild is still running, done or failed. */
function rebuildState(lastLine: string): RebuildView['state'] {
  if (lastLine.startsWith('rebuild:mnemo2: done')) return 'done'
  if (lastLine.startsWith('rebuild:mnemo2: failed')) return 'failed'
  return 'running'
}

/** The rebuild log's last lines while it was written in the last 30 minutes, else null. */
async function readRebuild($: EngineInterface, now: number): Promise<RebuildView | null> {
  try {
    const path = await rebuildLogPath($)
    const stat = await $.fs.stat(path)
    if (stat.kind !== 'file' || now - stat.mtimeMs > REBUILD_LIVE_MS) return null
    const length = Math.min(stat.size, REBUILD_READ_BYTES)
    const offset = stat.size - length
    if (length <= 0) return null
    const text = await $.fs.read(path, { offset, length })
    const lines = text.split(/\r?\n/)
    // Reading only the log's end can start mid-line: that piece is not a line.
    if (offset > 0 && lines.length > 0) lines.shift()
    const kept = lines.map(line => line.trimEnd()).filter(line => line.trim() !== '')
    if (kept.length === 0) return null
    const lastLine = kept[kept.length - 1] ?? ''
    return { lines: kept, lastLine, state: rebuildState(lastLine), size: stat.size, mtimeMs: stat.mtimeMs }
  } catch {
    return null
  }
}

/** The last band drawn, so an unchanged answer does not redraw. */
let last = ''
/** The `started_ms` of the run the mod last auto-opened the output pane for. */
let openedRun: number | null = null

async function refresh($: EngineInterface): Promise<void> {
  let next: Summary | null = null
  let unreachable = false
  try {
    const cwd = await $.session.cwd()
    const ran = await $.process.run(
      [await helperPath($), 'team-summary', '--json', '--cwd', cwd],
      { timeoutMs: 5000 },
    )
    if (ran.exitCode === 0) {
      next = parseSummary(ran.stdout)
      // A stopped Mnemo answers `{}` with exit 0 (the state during a rebuild):
      // a summary without a workers list is as unreachable as a failed helper.
      unreachable = next === null
    } else {
      unreachable = true
    }
  } catch {
    unreachable = true
  }
  const now = await $.clock.now()
  next = bandSummary(next, now)

  // A run that just started opens the pane once; the same run never reopens it.
  const check = next?.lead?.check
  if (check && check.started_ms !== openedRun) {
    openedRun = check.started_ms
    void $.ui.open({ id: 'mnemo-output', title: 'Mnemo output' }).catch(() => undefined)
  }

  // While Mnemo cannot answer, the rebuild log is the only work there is.
  const rebuilding = unreachable ? await readRebuild($, now) : null

  // A running check's started_ms never changes, so fold its elapsed minute into
  // the dedup key: a long command redraws once a minute instead of freezing.
  // The last run's elapsed minute and the rebuild log's size and mtime do the
  // same for the pane's other views.
  const tick = check
    ? `|${Math.floor((now - check.started_ms) / 60000)}`
    : next?.lead?.last
      ? `|${Math.floor((now - next.lead.last.finished_ms) / 60000)}`
      : ''
  const log = rebuilding ? `|${rebuilding.size}:${rebuilding.mtimeMs}` : ''
  const key = JSON.stringify(next) + tick + log
  if (key === last) return
  last = key
  await update($, summary, () => next)
  await update($, rebuild, () => rebuilding)
  $.ui.status(statusText(next))
}

async function openWorker($: EngineInterface, href: string): Promise<void> {
  const id = workerIdFromLink(href)
  if (!id) return
  try {
    const cwd = await $.session.cwd()
    const ran = await $.process.run(
      [await helperPath($), 'show-worker', id, '--cwd', cwd],
      { timeoutMs: 15000 },
    )
    if (ran.exitCode !== 0) {
      $.ui.toast(ran.stderr.trim().split('\n')[0] || `Could not open ${id} in Mnemo2`)
    }
  } catch {
    $.ui.toast(`Could not open ${id} in Mnemo2`)
  }
}

export const register: Register = on => {
  on('session.start', async ($, e, next) => {
    const started = await next(e)
    try {
      await $.command.register({
        name: 'mnemo-output',
        description: "Show Mnemo's live build and test output",
      })
    } catch {
      // A refused registration must not stop the band.
    }
    await refresh($)
    $.clock.every(POLL_MS, () => refresh($))
    return started
  })

  on('command.run', { command: 'mnemo-output' }, async $ => {
    await $.ui.open({ id: 'mnemo-output', title: 'Mnemo output' })
    return { text: 'Mnemo output pane opened.' }
  })

  // A dispatch, merge or stop shows at once instead of on the next tick.
  on('tool.call', async ($, e, next) => {
    const result = await next(e)
    if (e.tool.startsWith(MNEMO_TOOL)) void refresh($)
    return result
  })

  on('ui.render', { component: 'AbovePrompt' }, async ($, e, next) => {
    const value = await read($, summary)
    const rebuilding = await read($, rebuild)
    const workers = value?.workers ?? []
    const lead = value?.lead
    const live = rebuilding?.state === 'running' ? rebuilding : null
    if (e.props.hasSurvey || (workers.length === 0 && !hasLeadActivity(lead) && !live)) return next(e)

    const { Box, Markdown, Text } = $.ui.resolve(e)
    const text = bandMarkdown(workers, lead, await $.clock.now(), live)

    return (
      <Box flexDirection="column">
        <Text dimColor>Mnemo</Text>
        <Markdown
          key="mnemo-workers"
          text={text}
          onLinkPress={link => void openWorker($, link.href)}
        />
      </Box>
    )
  })

  on('ui.render', { component: 'Pane', requestId: 'mnemo-output' }, async ($, e) => {
    const { Box, Text } = $.ui.resolve(e)
    const value = await read($, summary)
    const rebuilding = await read($, rebuild)
    const lines = paneLines(value, rebuilding, await $.clock.now(), e.viewport?.rows ?? 24)
    return (
      <Box flexDirection="column">
        {lines.map(line => (
          <Text dimColor={line.dim}>{line.text}</Text>
        ))}
      </Box>
    )
  })
}
