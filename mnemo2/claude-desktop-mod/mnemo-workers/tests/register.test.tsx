import { expect, mock, test } from 'claude-code/testing'

import { bandMarkdown, bandSummary, hasLeadActivity, leadRows, RECENT_MS, statusText, waitingPlans } from '../hooks/register'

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

const PANE = {
  plugin: 'mnemo-workers',
  component: 'Pane',
  requestId: 'mnemo-output',
  props: {
    title: 'Mnemo output',
    isFocused: false,
    bodyColumns: 80,
    placement: 'dock',
    scroll: { offset: 0, bodyRows: 24 },
    view: {},
  },
} as const

const TAIL = Array.from({ length: 30 }, (_, index) => `line ${index + 1}`).join('\n')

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

test('waiting plans alone keep the band hidden', async ($, on) => {
  const lead = {
    check: null,
    queued: 0,
    steps: [
      { plan_id: '5c9548c6', plan_title: 'Show the lead work', step: 4, steps: 4, header: 'QA the band' },
      { plan_id: '4b97812c', plan_title: 'Band lists only running work', step: 2, steps: 2, header: 'Band test' },
    ],
    waiting_plans: 2,
  }
  const summary = { workers: [], open_plans: 2, running: 0, waiting: 0, lead }
  engine(on, JSON.stringify(summary), [])

  await $.session.start({ cwd: 'C:\\Mnemo', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...BAND, surface: 'desktop' })

  expect(await ui.find({ key: 'mnemo-workers' })).toBeUndefined()
  await ui.unmount()

  expect(hasLeadActivity(lead)).toBe(false)
  expect(bandSummary(summary, NOW)).toBeNull()
  expect(statusText(bandSummary(summary, NOW))).toBeUndefined()
})

test('band escapes markdown in the check command', () => {
  const lead = {
    check: { ...LEAD_CHECK, command: 'echo `x` *y* [z]' },
    queued: 0,
    steps: [{ plan_id: 'p1', plan_title: 'Fix [bug] *now* _x_ `y` \\ z', step: 1, steps: 2, header: 'a [link](x)' }],
  }
  expect(leadRows(lead, NOW)).toEqual(['- ▶ Lead check · echo \\`x\\` \\*y\\* \\[z\\] (3/7) 2m'])
})

test('the band ends with the number of waiting plans', async ($, on) => {
  const steps = Array.from({ length: 5 }, (_, index) => ({
    plan_id: `p${index}`,
    plan_title: `Plan ${index}`,
    step: 1,
    steps: 2,
    header: `Step ${index}`,
  }))
  const lead = { check: null, queued: 0, steps, waiting_plans: 7 }
  const summary = { workers: [SUMMARY.workers[0]!], open_plans: 7, running: 1, waiting: 0, lead }
  engine(on, JSON.stringify(summary), [])

  await $.session.start({ cwd: 'C:\\Mnemo', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...BAND, surface: 'desktop' })

  const band = await ui.find({ key: 'mnemo-workers' })
  const rows = (band?.text ?? '').trim().split('\n')
  expect(rows[rows.length - 1]).toBe('- ◆ 7 plans waiting')
  expect(band?.text).not.toContain('Lead ·')
  await ui.unmount()

  expect(statusText(bandSummary(summary, NOW))).toBe('Mnemo ▶1 ◆0')
})

test('one waiting plan reads singular and none adds no line', () => {
  const worker = SUMMARY.workers[0]!
  const one = bandMarkdown([worker], { check: null, queued: 0, steps: [], waiting_plans: 1 }, NOW).split('\n')
  expect(one[one.length - 1]).toBe('- ◆ 1 plan waiting')

  const none = bandMarkdown([worker], {
    check: null,
    queued: 0,
    steps: [{ plan_id: 'p1', plan_title: 'Plan', step: 1, steps: 2, header: 'Step' }],
    waiting_plans: 0,
  }, NOW)
  expect(none.split('\n').some(row => row.includes('waiting'))).toBe(false)
})

test('an older Mnemo without waiting_plans counts its steps', () => {
  const steps = [
    { plan_id: 'p1', plan_title: 'First plan', step: 1, steps: 2, header: 'Step one' },
    { plan_id: 'p2', plan_title: 'Second plan', step: 2, steps: 3, header: null },
  ]
  const lead = { check: null, queued: 0, steps }
  expect(waitingPlans(lead)).toBe(2)
  expect(waitingPlans(undefined)).toBe(0)
  expect(bandMarkdown([SUMMARY.workers[0]!], lead, NOW).endsWith('- ◆ 2 plans waiting')).toBe(true)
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
test('the pane shows the running command, finished commands and the tail', async ($, on) => {
  const summary = {
    workers: [],
    open_plans: 1,
    running: 0,
    waiting: 0,
    lead: {
      check: {
        ...LEAD_CHECK,
        started_ms: NOW - 4 * MINUTE,
        output_tail: TAIL,
        finished: [
          { command: 'cargo build --workspace', status: 'passed', duration_ms: 70_000 },
          { command: 'cargo clippy --workspace', status: 'failed', duration_ms: 5_000 },
        ],
      },
      queued: 0,
      steps: [],
    },
  }
  engine(on, JSON.stringify(summary), [])

  await $.session.start({ cwd: 'C:\\Mnemo', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...PANE, surface: 'desktop' })

  expect((await ui.find({ type: 'Text', text: /▶ Lead check/ }))?.text)
    .toBe('▶ Lead check · cargo test --workspace (3/7) · 4m')
  expect((await ui.find({ type: 'Text', text: /cargo build/ }))?.text)
    .toBe('✓ cargo build --workspace · 1m')
  expect((await ui.find({ type: 'Text', text: /cargo clippy/ }))?.text)
    .toBe('✗ cargo clippy --workspace · 5s')
  expect((await ui.find({ type: 'Text', text: /^line 30$/ }))?.text).toBe('line 30')
  expect(await ui.find({ type: 'Text', text: /^line 9$/ })).toBeUndefined()
  await ui.unmount()
})

test('a new run opens the pane once', async ($, on) => {
  const clock = mock.clock(on, { now: NOW })
  const opens: { id: string; title?: string }[] = []
  on('env.get', () => ({ value: 'C:\\Users\\me' }))
  on('session.cwd', () => ({ value: 'C:\\Mnemo' }))
  on('session.start', (_: unknown, e: { cwd: string }) => ({ cwd: e.cwd }))
  on('ui.status', () => ({ value: undefined }))
  on('ui.toast', () => ({ value: undefined }))
  on('ui.open', (_: unknown, e: { id: string; title?: string }) => {
    opens.push(e)
    return { value: { isPlaced: true } }
  })
  const stdout = JSON.stringify({
    workers: [],
    open_plans: 1,
    running: 0,
    waiting: 0,
    lead: { check: { ...LEAD_CHECK, started_ms: NOW - 7 * MINUTE }, queued: 0, steps: [] },
  })
  on('process.run', () => ({
    value: { exitCode: 0, stdout, stderr: '', isStdoutTruncated: false, isStderrTruncated: false },
  }))

  await $.session.start({ cwd: 'C:\\Mnemo', surface: 'desktop', isInteractive: true })
  expect(opens).toHaveLength(1)
  expect(opens[0]).toEqual({ id: 'mnemo-output', title: 'Mnemo output' })

  await clock.advance(MINUTE)
  expect(opens).toHaveLength(1)
})

test('the pane shows the last run when nothing runs', async ($, on) => {
  const summary = {
    workers: [],
    open_plans: 1,
    running: 0,
    waiting: 0,
    lead: {
      check: null,
      queued: 0,
      steps: [],
      last: {
        kind: 'lead',
        worker_ids: [],
        result: 'passed',
        started_ms: NOW - 10 * MINUTE,
        finished_ms: NOW - 5 * MINUTE,
        duration_ms: 5 * MINUTE,
        commands: [
          { command: 'cargo build --workspace', status: 'passed', duration_ms: 70_000 },
          { command: 'cargo test --workspace', status: 'flaky', duration_ms: 13_000 },
        ],
        note: null,
      },
    },
  }
  engine(on, JSON.stringify(summary), [])

  await $.session.start({ cwd: 'C:\\Mnemo', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...PANE, surface: 'desktop' })

  expect((await ui.find({ type: 'Text', text: /passed/ }))?.text)
    .toBe('✓ Lead check passed · 2 commands · 5m · 5m ago')
  expect((await ui.find({ type: 'Text', text: /cargo build/ }))?.text)
    .toBe('✓ cargo build --workspace · 1m')
  expect((await ui.find({ type: 'Text', text: /cargo test/ }))?.text)
    .toBe('~ cargo test --workspace · 13s')
  await ui.unmount()
})

test('the pane shows the rebuild log while Mnemo is down', async ($, on) => {
  const log = [
    'rebuild:mnemo2: started 2026-12-18T10:00:00.000Z',
    'Compiling mnemo v0.1.0',
    'Compiling mnemo-app v0.1.0',
    '',
  ].join('\r\n')
  mock.clock(on, { now: NOW })
  on('env.get', () => ({ value: 'C:\\Users\\me' }))
  on('session.cwd', () => ({ value: 'C:\\Mnemo' }))
  on('session.start', (_: unknown, e: { cwd: string }) => ({ cwd: e.cwd }))
  on('ui.status', () => ({ value: undefined }))
  on('ui.toast', () => ({ value: undefined }))
  on('ui.open', () => ({ value: { isPlaced: true } }))
  const reads: { path: string; offset?: number; length?: number }[] = []
  on('fs.stat', (_: unknown, e: { path: string }) => {
    expect(e.path).toBe('C:\\Users\\me\\.mnemo\\logs\\rebuild-mnemo2.log')
    return { value: { kind: 'file', size: 100, mtimeMs: NOW - MINUTE, isLink: false } }
  })
  on('fs.read', (_: unknown, e: { path: string; offset?: number; length?: number }) => {
    reads.push(e)
    return { value: log }
  })
  on('process.run', () => ({
    value: { exitCode: 1, stdout: '', stderr: 'Mnemo2 is rebuilding', isStdoutTruncated: false, isStderrTruncated: false },
  }))

  await $.session.start({ cwd: 'C:\\Mnemo', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...PANE, surface: 'desktop' })

  expect((await ui.find({ type: 'Text', text: '▶ Mnemo rebuild' }))?.text).toBe('▶ Mnemo rebuild')
  expect((await ui.find({ type: 'Text', text: /Compiling mnemo v/ }))?.text).toBe('Compiling mnemo v0.1.0')
  expect((await ui.find({ type: 'Text', text: /Compiling mnemo-app/ }))?.text).toBe('Compiling mnemo-app v0.1.0')
  await ui.unmount()

  expect(reads).toHaveLength(1)
  expect(reads[0]).toMatchObject({ path: 'C:\\Users\\me\\.mnemo\\logs\\rebuild-mnemo2.log', offset: 0, length: 100 })

  const band = await $.ui.mount({ ...BAND, surface: 'desktop' })
  expect((await band.find({ key: 'mnemo-workers' }))?.text).toContain('- ▶ Mnemo rebuild · Compiling mnemo-app v0.1.0')
  await band.unmount()
})

test('the pane shows the rebuild log when team-summary answers {}', async ($, on) => {
  const log = [
    'rebuild:mnemo2: started 2026-12-18T10:00:00.000Z',
    'Compiling mnemo v0.1.0',
    '',
  ].join('\r\n')
  mock.clock(on, { now: NOW })
  on('env.get', () => ({ value: 'C:\\Users\\me' }))
  on('session.cwd', () => ({ value: 'C:\\Mnemo' }))
  on('session.start', (_: unknown, e: { cwd: string }) => ({ cwd: e.cwd }))
  on('ui.status', () => ({ value: undefined }))
  on('ui.toast', () => ({ value: undefined }))
  on('ui.open', () => ({ value: { isPlaced: true } }))
  on('fs.stat', () => ({ value: { kind: 'file', size: 80, mtimeMs: NOW - MINUTE, isLink: false } }))
  on('fs.read', () => ({ value: log }))
  on('process.run', () => ({
    value: { exitCode: 0, stdout: '{}', stderr: '', isStdoutTruncated: false, isStderrTruncated: false },
  }))

  await $.session.start({ cwd: 'C:\\Mnemo', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...PANE, surface: 'desktop' })
  expect((await ui.find({ type: 'Text', text: '▶ Mnemo rebuild' }))?.text).toBe('▶ Mnemo rebuild')
  expect((await ui.find({ type: 'Text', text: /Compiling mnemo v/ }))?.text).toBe('Compiling mnemo v0.1.0')
  await ui.unmount()

  const band = await $.ui.mount({ ...BAND, surface: 'desktop' })
  expect((await band.find({ key: 'mnemo-workers' }))?.text).toContain('- ▶ Mnemo rebuild · Compiling mnemo v0.1.0')
  await band.unmount()
})

test('a lead_run shows as a Lead run row in the band', async ($, on) => {
  const run = {
    ...LEAD_CHECK,
    kind: 'command' as const,
    command: 'cargo build --workspace',
    command_number: 1,
    commands: 1,
    started_ms: NOW - 30_000,
  }
  expect(leadRows({ check: run, queued: 0, steps: [] }, NOW))
    .toEqual(['- ▶ Lead run · cargo build --workspace 30s'])

  const summary = { workers: [], open_plans: 1, running: 0, waiting: 0, lead: { check: run, queued: 0, steps: [] } }
  engine(on, JSON.stringify(summary), [])

  await $.session.start({ cwd: 'C:\\Mnemo', surface: 'desktop', isInteractive: true })
  const ui = await $.ui.mount({ ...BAND, surface: 'desktop' })
  expect((await ui.find({ key: 'mnemo-workers' }))?.text)
    .toContain('- ▶ Lead run · cargo build --workspace 30s')
  await ui.unmount()
})

test('an older summary without last still renders', async ($, on) => {
  const older = {
    workers: [SUMMARY.workers[0]],
    open_plans: 1,
    running: 1,
    waiting: 0,
    lead: { check: null, queued: 0, steps: [] },
  }
  engine(on, JSON.stringify(older), [])

  await $.session.start({ cwd: 'C:\\Mnemo', surface: 'desktop', isInteractive: true })
  const band = await $.ui.mount({ ...BAND, surface: 'desktop' })
  expect((await band.find({ key: 'mnemo-workers' }))?.text).toContain('gates33')
  await band.unmount()

  const ui = await $.ui.mount({ ...PANE, surface: 'desktop' })
  expect((await ui.find({ type: 'Text', text: 'Nothing is running.' }))?.text).toBe('Nothing is running.')
  await ui.unmount()
})

test('the mnemo-output slash command opens the pane', async ($, on) => {
  const opens: { id: string; title?: string }[] = []
  const commands: { name: string; description: string }[] = []
  on('env.get', () => ({ value: 'C:\\Users\\me' }))
  on('session.cwd', () => ({ value: 'C:\\Mnemo' }))
  on('session.start', (_: unknown, e: { cwd: string }) => ({ cwd: e.cwd }))
  on('clock.now', () => ({ value: NOW }))
  on('clock.every', () => ({ value: undefined }))
  on('ui.status', () => ({ value: undefined }))
  on('ui.toast', () => ({ value: undefined }))
  on('ui.open', (_: unknown, e: { id: string; title?: string }) => {
    opens.push(e)
    return { value: { isPlaced: true } }
  })
  on('command.register', (_: unknown, e: { name: string; description: string }) => {
    commands.push(e)
    return { value: { command: e.name } }
  })
  on('process.run', () => ({
    value: {
      exitCode: 0,
      stdout: JSON.stringify({ workers: [], open_plans: 0, running: 0, waiting: 0 }),
      stderr: '',
      isStdoutTruncated: false,
      isStderrTruncated: false,
    },
  }))

  await $.session.start({ cwd: 'C:\\Mnemo', surface: 'desktop', isInteractive: true })
  expect(commands).toEqual([{ name: 'mnemo-output', description: "Show Mnemo's live build and test output" }])

  const result = await $.command.run({
    command: 'mnemo-output',
    args: '',
    origin: { kind: 'composer' },
    presentation: { isFullscreen: false, columns: 80 },
  })
  expect(result.text).toBe('Mnemo output pane opened.')
  expect(opens).toEqual([{ id: 'mnemo-output', title: 'Mnemo output' }])
})
