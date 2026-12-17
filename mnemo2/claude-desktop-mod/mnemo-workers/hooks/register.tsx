import { atom, read, update } from 'claude-code'
import type { EngineInterface, Register } from 'claude-code'

import type { Summary, SummaryLead, SummaryWorker } from '../types'

const summary = atom({ plugin: 'mnemo-workers', key: 'summary' } as const, null)

/** Statuses in which a worker is doing work right now. */
const ACTIVE = new Set(['dispatching', 'working', 'fixing', 'merging'])
/** Blocked on the person's approval or answer: shown until answered. */
const BLOCKED = 'needs_you'
/** How long a finished worker stays in the band after its last activity. */
export const RECENT_MS = 2 * 60 * 1000
/** How many worker rows the band shows before "+N more". */
const MAX_ROWS = 6
/** How many plan steps waiting on the lead the band shows. */
const MAX_LEAD_STEPS = 3
const POLL_MS = 4000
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

/** Whether the summary carries lead work to show: a running check, a queue or a waiting step. */
export function hasLeadActivity(lead?: SummaryLead): boolean {
  return !!lead && (lead.check != null || lead.queued > 0 || lead.steps.length > 0)
}

/** The summary cut down to the workers the band shows, or null when neither workers nor lead work show. */
export function bandSummary(value: Summary | null, now: number): Summary | null {
  if (!value) return null
  const workers = shownWorkers(value, now)
  if (workers.length === 0 && !hasLeadActivity(value.lead)) return null
  return { ...value, workers }
}

/** The status entry for the shown work: "Mnemo ▶2 ◆1", or nothing. */
export function statusText(value: Summary | null): string | undefined {
  const workers = value?.workers ?? []
  const lead = value?.lead
  const activeWorkers = workers.filter(isActive).length
  const active = activeWorkers + (lead?.check ? 1 : 0)
  const other = workers.length - activeWorkers + Math.min(lead?.steps.length ?? 0, MAX_LEAD_STEPS)
  if (active === 0 && other === 0) return undefined
  return `Mnemo ▶${active} ◆${other}`
}

/** Escapes Markdown characters so a title, header or command cannot form links or emphasis. */
function escapeMarkdown(text: string): string {
  return text.replace(/[\\`*_[\]]/g, char => `\\${char}`)
}

/** The band's rows for the lead's own work: running check, queue note and waiting plan steps. */
export function leadRows(lead: SummaryLead | undefined, now: number): string[] {
  if (!lead) return []
  const rows: string[] = []
  const queuedNote = lead.queued > 0 ? ` · +${lead.queued} queued` : ''
  if (lead.check) {
    const check = lead.check
    const command = escapeMarkdown(check.command || 'starting')
    const number = check.command_number != null ? ` (${check.command_number}/${check.commands})` : ''
    const tail = `${command}${number} ${elapsed(now - check.started_ms)}${queuedNote}`
    if (check.kind === 'train') {
      rows.push(`- ▶ Merge check (${check.worker_ids.join(', ')}) · ${tail}`)
    } else if (check.kind === 'worker') {
      rows.push(`- ▶ Check ${check.worker_ids[0] ?? ''} · ${tail}`)
    } else {
      rows.push(`- ▶ Lead check · ${tail}`)
    }
  } else if (lead.queued > 0) {
    rows.push(`- ◆ ${lead.queued} check ${lead.queued === 1 ? 'run' : 'runs'} queued`)
  }
  for (const step of lead.steps.slice(0, MAX_LEAD_STEPS)) {
    const title = escapeMarkdown(step.plan_title)
    const header = step.header != null ? `: ${escapeMarkdown(step.header)}` : ''
    rows.push(`- ◆ Lead · ${title} — step ${step.step}/${step.steps}${header}`)
  }
  return rows
}

export function elapsed(ms: number): string {
  const minutes = Math.floor(ms / 60000)
  if (minutes < 1) return `${Math.max(0, Math.floor(ms / 1000))}s`
  if (minutes < 60) return `${minutes}m`
  return `${Math.floor(minutes / 60)}h ${minutes % 60}m`
}

/** The band's markdown: the lead's rows first, then one line per worker, the name a link that opens it. */
export function bandMarkdown(workers: SummaryWorker[], lead?: SummaryLead, now = 0): string {
  const rows = leadRows(lead, now)
  rows.push(...workers.slice(0, MAX_ROWS).map(worker => {
    const glyph = isActive(worker) ? '▶' : '◆'
    const status = (worker.agent_phase || worker.status).replace(/_/g, ' ')
    const model = worker.model_short || worker.model || '?'
    return `- ${glyph} [${worker.name}](${LINK}${encodeURIComponent(worker.id)}) · ${model} · ${status} ${elapsed(worker.elapsed_ms)}`
  }))
  const more = workers.length - MAX_ROWS
  if (more > 0) rows.push(`- +${more} more`)
  return rows.join('\n')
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

/** The last band drawn, so an unchanged answer does not redraw. */
let last = ''

async function refresh($: EngineInterface): Promise<void> {
  let next: Summary | null = null
  try {
    const cwd = await $.session.cwd()
    const ran = await $.process.run(
      [await helperPath($), 'team-summary', '--json', '--cwd', cwd],
      { timeoutMs: 5000 },
    )
    next = ran.exitCode === 0 ? parseSummary(ran.stdout) : null
  } catch {
    next = null
  }
  const now = await $.clock.now()
  next = bandSummary(next, now)
  // A running check's started_ms never changes, so fold its elapsed minute into
  // the dedup key: a long command redraws once a minute instead of freezing.
  const check = next?.lead?.check
  const tick = check ? `|${Math.floor((now - check.started_ms) / 60000)}` : ''
  const key = JSON.stringify(next) + tick
  if (key === last) return
  last = key
  await update($, summary, () => next)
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
    await refresh($)
    $.clock.every(POLL_MS, () => refresh($))
    return started
  })

  // A dispatch, merge or stop shows at once instead of on the next tick.
  on('tool.call', async ($, e, next) => {
    const result = await next(e)
    if (e.tool.startsWith(MNEMO_TOOL)) void refresh($)
    return result
  })

  on('ui.render', { component: 'AbovePrompt' }, async ($, e, next) => {
    const value = await read($, summary)
    const workers = value?.workers ?? []
    const lead = value?.lead
    if (e.props.hasSurvey || (workers.length === 0 && !hasLeadActivity(lead))) return next(e)

    const { Box, Markdown, Text } = $.ui.resolve(e)
    const text = bandMarkdown(workers, lead, await $.clock.now())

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
}
