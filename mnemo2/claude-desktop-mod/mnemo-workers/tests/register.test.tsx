import { expect, mock, test } from 'claude-code/testing'

import { bandMarkdown, bandSummary, hasLeadActivity, leadRows, RECENT_MS, statusText } from '../hooks/register'

const NOW = 1_800_000_000_000
const MINUTE = 60_000

const SUMMARY = {
  workers: [
    { id: 'gates33', name: 'gates33', model: 'Kimi/kimi-k3.1-pro', model_short: 'kimi', tier: 'difficult', status: 'working', needs_you: false, elapsed_ms: 720000, last_activity_ms: NOW - 30 * MINUTE },
    { id: 'skills33', name: 'skills33', model: 'Ollama Cloud/glm-5.3', model_short: 'glm', tier: 'average', status: 'in_review', needs_you: true, elapsed_ms: 60000, last_activity_ms: NOW - MINUTE },
    { id: 'audit26', name: 'Audit audit26', model: 'Ollama Cloud/glm-5.3', model_short: 'glm', tier: null, status: 'completed', needs_you: true, elapsed_ms: 90000, last_activity_ms: NOW - 10 * MINUTE },
    { id: 'asks40', name: 'asks40', model: 'Ollama Cloud/glm-5.3', model_short: 'glm', tier: 'average', status: 'needs_you', needs_you: true, elapsed_ms: 90000, last_activity_ms: NOW - 20 * MINUTE },
    { id: 'old01', name: 'old01', model: 'Ollama Cloud/glm-5.3', model_short: 'glm', tier: 'average', status: 'merged', needs_you: false, elapsed_ms: 1000, last_activity_ms: NOW - MINUTE },
  ],
  open_plans: 1,
  running: 1,
  waiting: 3,
}

const BAND = {
  plugin: 'mnemo-workers',
  component: 'AbovePrompt',
  props: { hasSurvey: false } as any,
} as const

type Ran = { argv: readonly string[] }

function engine(on: any, stdout: string, calls: Ran[]) {
  on('env.get', () => ({ value: 'C:\\Users\\me' }))
  on('session.cwd', () => ({ value: 'C:\\Mnemo' }))
  on('session.start', (_: unknown, e: { cwd: string }) => ({ cwd: e.cwd }))
  on('clock.now', () => ({ value: NOW }))
  on('clock.every', () => ({ value: {} }))
  on('ui.status', () => ({ value: undefined }))
  on('ui.toast', () => ({ value: undefined }))
  on('process.run', (_: unknown, e: Ran) => {
    calls.push(e)
    return { value: { exitCode: 0, stdout, stderr: '' } }
  })
}

test('the band lists active, blocked and just-finished workers and opens one', async ($, on) => {
  const calls: Ran[] = []
  engine(on, JSON.stringify(SUMMARY), calls)

  await $.session.start({ cwd: 'C:\\Mnemo', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...BAND, surface: 'desktop' })

  const band = await ui.find({ key: 'mnemo-workers' })
  expect(band?.text).toContain('gates33')
  expect(band?.text).toContain('kimi')
  expect(band?.text).toContain('skills33')
  expect(band?.text).toContain('glm')
  expect(band?.text).toContain('asks40')
  expect(band?.text).not.toContain('audit26')
  expect(band?.text).not.toContain('old01')

  await ui.press({ key: 'mnemo-workers', link: { href: 'https://mnemo.invalid/worker/gates33' } })
  const shown = calls.find(call => call.argv[1] === 'show-worker')
  expect(shown?.argv.slice(1, 3)).toEqual(['show-worker', 'gates33'])
  await ui.unmount()
})

test('a finished worker leaves the band two minutes after its last activity', () => {
  const ids = (now: number) => bandSummary(SUMMARY, now)?.workers.map(worker => worker.id) ?? []

  expect(ids(NOW)).toEqual(['gates33', 'asks40', 'skills33'])
  expect(ids(NOW - MINUTE + RECENT_MS)).toContain('skills33')
  expect(ids(NOW - MINUTE + RECENT_MS + 1)).toEqual(['gates33', 'asks40'])
})

test('with nothing running, blocked or recent, there is no band', () => {
  const idle = { ...SUMMARY, workers: SUMMARY.workers.filter(worker => worker.status === 'completed' || worker.status === 'merged') }
  expect(bandSummary(idle, NOW)).toBeNull()
})

test('outside a Mnemo2 project the band stays out of the way', async ($, on) => {
  engine(on, '{}', [])
  on('ui.render', ($: any, e: any) => {
    const { Text } = $.ui.resolve(e)
    return <Text>engine</Text>
  })

  await $.session.start({ cwd: 'C:\\elsewhere', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...BAND, surface: 'desktop' })

  expect(await ui.find({ key: 'mnemo-workers' })).toBeUndefined()
  await ui.unmount()
})


const LEAD_CHECK = {
  kind: 'lead' as const,
  worker_ids: [],
  command: 'cargo test --workspace',
  command_number: 3,
  commands: 7,
  started_ms: NOW - 2 * MINUTE,
}

test('band shows the running lead check with its command and queue', async ($, on) => {
  const summary = {
    workers: [],
    open_plans: 1,
    running: 0,
    waiting: 0,
    lead: { check: LEAD_CHECK, queued: 2, steps: [] },
  }
  engine(on, JSON.stringify(summary), [])

  await $.session.start({ cwd: 'C:\\Mnemo', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...BAND, surface: 'desktop' })

  const band = await ui.find({ key: 'mnemo-workers' })
  expect(band?.text).toContain('- ▶ Lead check · cargo test --workspace (3/7) 2m · +2 queued')
  await ui.unmount()

  expect(statusText(bandSummary(summary, NOW))).toEqual('Mnemo ▶1 ◆0')
  const train = { ...LEAD_CHECK, kind: 'train' as const, worker_ids: ['w1', 'w2'], command_number: 1, commands: 4 }
  expect(leadRows({ check: train, queued: 0, steps: [] }, NOW))
    .toEqual(['- ▶ Merge check (w1, w2) · cargo test --workspace (1/4) 2m'])
  const single = { ...LEAD_CHECK, kind: 'worker' as const, worker_ids: ['w1'], command: null, command_number: null }
  expect(leadRows({ check: single, queued: 0, steps: [] }, NOW))
    .toEqual(['- ▶ Check w1 · starting 2m'])
  expect(leadRows({ check: null, queued: 1, steps: [] }, NOW)).toEqual(['- ◆ 1 check run queued'])
  expect(leadRows({ check: null, queued: 3, steps: [] }, NOW)).toEqual(['- ◆ 3 check runs queued'])
})

test('band lists a plan step waiting on the lead with no workers', async ($, on) => {
  const summary = {
    workers: [],
    open_plans: 1,
    running: 0,
    waiting: 0,
    lead: {
      check: null,
      queued: 0,
      steps: [{ plan_id: '5c9548c6', plan_title: 'Show the lead work', step: 4, steps: 4, header: 'QA the band' }],
    },
  }
  engine(on, JSON.stringify(summary), [])

  await $.session.start({ cwd: 'C:\\Mnemo', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...BAND, surface: 'desktop' })

  const band = await ui.find({ key: 'mnemo-workers' })
  expect(band?.text).toContain('- ◆ Lead · Show the lead work — step 4/4: QA the band')
  await ui.unmount()

  expect(statusText(bandSummary(summary, NOW))).toEqual('Mnemo ▶0 ◆1')
})

test('band escapes markdown in plan titles', () => {
  const lead = {
    check: { ...LEAD_CHECK, command: 'echo `x` *y* [z]' },
    queued: 0,
    steps: [{ plan_id: 'p1', plan_title: 'Fix [bug] *now* _x_ `y` \\ z', step: 1, steps: 2, header: 'a [link](x)' }],
  }
  expect(leadRows(lead, NOW)).toEqual([
    '- ▶ Lead check · echo \\`x\\` \\*y\\* \\[z\\] (3/7) 2m',
    '- ◆ Lead · Fix \\[bug\\] \\*now\\* \\_x\\_ \\`y\\` \\\\ z — step 1/2: a \\[link\\](x)',
  ])
})

test('band stays hidden with no workers and no lead activity', () => {
  const idle = {
    workers: [],
    open_plans: 1,
    running: 0,
    waiting: 0,
    lead: { check: null, queued: 0, steps: [] },
  }
  expect(hasLeadActivity(idle.lead)).toBe(false)
  expect(bandSummary(idle, NOW)).toBeNull()
  expect(bandSummary({ ...idle, lead: undefined }, NOW)).toBeNull()
})

test('a summary without lead keeps the old band', () => {
  const band = bandSummary(SUMMARY, NOW)
  expect(band?.workers.map(worker => worker.id)).toEqual(['gates33', 'asks40', 'skills33'])
  expect(band?.lead).toBeUndefined()
  const rows = bandMarkdown(band?.workers ?? [], band?.lead, NOW).split('\n')
  expect(rows[0]).toEqual('- ▶ [gates33](https://mnemo.invalid/worker/gates33) · kimi · working 12m')
  expect(rows.some(row => row.includes('Lead'))).toBe(false)
  expect(statusText(band)).toEqual('Mnemo ▶1 ◆2')
})


test('a long lead check redraws with its new elapsed minute', async ($, on) => {
  const clock = mock.clock(on, { now: NOW })
  on('env.get', () => ({ value: 'C:\\Users\\me' }))
  on('session.cwd', () => ({ value: 'C:\\Mnemo' }))
  on('session.start', (_: unknown, e: { cwd: string }) => ({ cwd: e.cwd }))
  on('ui.status', () => ({ value: undefined }))
  on('ui.toast', () => ({ value: undefined }))
  const stdout = JSON.stringify({
    workers: [],
    open_plans: 1,
    running: 0,
    waiting: 0,
    lead: { check: LEAD_CHECK, queued: 0, steps: [] },
  })
  on('process.run', () => ({ value: { exitCode: 0, stdout, stderr: '', isStdoutTruncated: false, isStderrTruncated: false } }))

  await $.session.start({ cwd: 'C:\\Mnemo', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...BAND, surface: 'desktop' })

  const band = await ui.find({ key: 'mnemo-workers' })
  expect(band?.text).toContain('- ▶ Lead check · cargo test --workspace (3/7) 2m')

  // The summary is identical a minute later; only the clock moved.
  await clock.advance(MINUTE)
  const later = await ui.find({ key: 'mnemo-workers' })
  expect(later?.text).toContain('- ▶ Lead check · cargo test --workspace (3/7) 3m')
  await ui.unmount()
})
