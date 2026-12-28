import assert from 'node:assert/strict'
import {spawnSync} from 'node:child_process'
import {test} from 'node:test'
import {withServer} from './lsp-client.mjs'

const exe = process.argv[2]
assert(exe, 'usage: node --test-reporter=tap crates/zil-ide/tests/formal-prove.mjs <zil-lsp>')

function hasZ3() {
  const res = spawnSync('z3', ['--version'], {stdio: 'ignore'})
  return res.status === 0
}

const MAIN_ZIL = `import math;

pub fn main() -> i32 {
    let v = math.inc_pos(5);
    if v == 6 {
        return 0;
    }
    return 1;
}
`

const MATH_ZIL = `pub fn inc_pos(x: i64) -> i64 {
    return x + 1;
}
`

const GOOD_ZILP = `#spec inc_pos {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x + 1 && result > 0
}
`

const BAD_ZILP = `#spec inc_pos {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x + 2
}
`

const KERNEL_LEMMA_ZIL = `pub fn add_one(x: i64) -> i64 {
    return x + 1;
}

#lemma id_refl(a: i64) {
    ensures a == a
    #proof { refl }
}

pub fn main() -> i32 {
    if add_one(1) == 2 { return 0; }
    return 1;
}
`

test('ordinary editing, save, navigation, and .zilp sidecar edits trigger zero prover calls', async () => {
  await withServer(
    exe,
    {'main.zil': MAIN_ZIL, 'math.zil': MATH_ZIL, 'math.zilp': GOOD_ZILP},
    async ({open, change, save, jobs, proves, proofStatuses, wait, request, uri, capabilities}) => {
      assert(capabilities.codeLensProvider, 'expected codeLensProvider capability')
      assert(
        capabilities.executeCommandProvider?.commands?.includes('zil.prove'),
        'expected zil.prove command capability',
      )
      assert(
        capabilities.executeCommandProvider?.commands?.includes('zil.cancelProve'),
        'expected zil.cancelProve command capability',
      )

      open('main.zil', MAIN_ZIL, 1)
      open('math.zil', MATH_ZIL, 1)
      open('math.zilp', GOOD_ZILP, 1)
      await wait(() => jobs.find(j => j.kind === 'verify' && j.status === 'Success'), 'initial verify')

      // Editing an open `.zilp` buffer updates the workspace overlay without running standalone Layer-1 `.zil` checks on `.zilp`.
      const jobsBeforeZilpEdit = jobs.length
      change('math.zilp', 2, BAD_ZILP)
      const lenses = await request('textDocument/codeLens', {
        textDocument: {uri: uri('math.zilp')},
      })
      assert.equal(lenses.error, undefined)
      assert.equal(lenses.result.length, 1)
      assert.equal(lenses.result[0].command.command, 'zil.prove')
      assert(lenses.result[0].command.title.includes('#spec inc_pos'))

      // Ordinary hover, definition, references, and save must NEVER invoke formal verification.
      const hover = await request('textDocument/hover', {
        textDocument: {uri: uri('main.zil')},
        position: {line: 3, character: 18},
      })
      assert(hover.result?.contents?.value?.includes('inc_pos'))
      save('main.zil')
      await request('textDocument/definition', {
        textDocument: {uri: uri('main.zil')},
        position: {line: 3, character: 18},
      })
      await request('textDocument/references', {
        textDocument: {uri: uri('math.zil')},
        position: {line: 0, character: 8},
        context: {includeDeclaration: true},
      })

      assert.equal(proves.length, 0, 'ordinary editor activity must never invoke formal prover')
      assert.equal(proofStatuses.length, 0, 'ordinary editor activity must never emit proof status')
      assert(
        jobs.slice(jobsBeforeZilpEdit).every(j => !j.path.endsWith('.zilp')),
        'must never schedule Layer-1 Parse/Verify jobs on .zilp files',
      )
    },
    ['main.zil'],
  )
})

test('explicit kernel prove, cancelProve, missing Lean tool degradation, and edit invalidation', async () => {
  await withServer(
    exe,
    {'main.zil': KERNEL_LEMMA_ZIL},
    async ({open, change, jobs, published, proofStatuses, wait, request, uri, path}) => {
      open('main.zil', KERNEL_LEMMA_ZIL, 1)
      await wait(() => jobs.find(j => j.kind === 'verify' && j.status === 'Success'), 'initial verify')

      // Idle cancelProve returns { cancelled: false }.
      const idleCancel = await request('zil/cancelProve', {})
      assert.deepEqual(idleCancel.result, {cancelled: false})

      // CodeLens finds #lemma in `.zil`.
      const lenses = await request('textDocument/codeLens', {
        textDocument: {uri: uri('main.zil')},
      })
      assert(lenses.result.length >= 1, `expected >= 1 lens, got ${JSON.stringify(lenses.result)}`)

      // Pure K1-K8 kernel proof succeeds with zero external solver invocations (works with or without z3).
      const kernelProved = await request('zil/prove', {
        uri: uri('main.zil'),
        level: 'smt',
        strict: true,
      })
      assert.equal(kernelProved.error, undefined)
      assert.equal(kernelProved.result.status, 'Proved')
      assert.equal(kernelProved.result.verdict, 'Proved')
      assert(kernelProved.result.proverCalls > 0)
      assert.equal(kernelProved.result.externalSolvers, 0)

      // L4 Lean with missing binary must degrade gracefully to Incomplete + ToolUnavailable warning, NEVER Proved.
      const beforeDiagCount = published.length
      const missingLean = await request('zil/prove', {
        uri: uri('main.zil'),
        level: 'lean',
        leanBin: path('definitely-missing-lean-exe'),
      })
      assert.equal(missingLean.error, undefined)
      assert.equal(missingLean.result.status, 'Incomplete')
      assert.equal(missingLean.result.verdict, 'Incomplete')
      assert(
        missingLean.result.obligations.some(o => o.status === 'ToolUnavailable'),
        `expected ToolUnavailable obligation, got ${JSON.stringify(missingLean.result.obligations)}`,
      )
      const proveDiag = await wait(
        () =>
          published
            .slice(beforeDiagCount)
            .find(p => p.file === 'main.zil' && p.diagnostics.some(d => d.source === 'zil-prove')),
        'zil-prove ToolUnavailable diagnostic',
      )
      assert(
        proveDiag.diagnostics.some(
          d => d.source === 'zil-prove' && d.code === 'W-PROVE-TOOL-UNAVAILABLE',
        ),
      )

      // Editing the buffer must immediately invalidate & clear `zil-prove` diagnostics without auto-reproving.
      const beforeInvalidatePub = published.length
      const beforeStatusCount = proofStatuses.length
      change('main.zil', 2, KERNEL_LEMMA_ZIL + '\n')
      const cleared = await wait(
        () =>
          published
            .slice(beforeInvalidatePub)
            .find(p => p.file === 'main.zil' && p.diagnostics.every(d => d.source !== 'zil-prove')),
        'cleared zil-prove diagnostic after edit',
      )
      assert(cleared)
      const invStatus = await wait(
        () => proofStatuses.slice(beforeStatusCount).find(s => s.status === 'Invalidated'),
        'Invalidated proof status',
      )
      assert.equal(invStatus.status, 'Invalidated')
    },
    ['main.zil'],
  )
})

test(
  'explicit zil/prove over unsaved multi-module .zil + .zilp reports bounded honesty, counterexample spans, and clean re-prove',
  {skip: !hasZ3() && process.platform !== 'linux' ? 'z3 not installed on non-Linux runner' : false},
  async () => {
    await withServer(
      exe,
      {'main.zil': MAIN_ZIL, 'math.zil': MATH_ZIL, 'math.zilp': GOOD_ZILP},
      async ({open, change, jobs, published, proves, proofStatuses, wait, request, uri, checkDisk}) => {
        open('main.zil', MAIN_ZIL, 1)
        open('math.zil', MATH_ZIL, 1)
        // Open unsaved failing `.zilp` in memory while disk still holds `GOOD_ZILP`.
        open('math.zilp', BAD_ZILP, 1)
        await wait(() => jobs.find(j => j.kind === 'verify' && j.status === 'Success'), 'initial verify')

        const beforePub = published.length
        const failed = await request('workspace/executeCommand', {
          command: 'zil.prove',
          arguments: [{uri: uri('math.zilp'), level: 'smt', solver: 'z3'}],
        })
        assert.equal(failed.error, undefined)
        assert.equal(failed.result.status, 'Failed')
        assert.equal(failed.result.verdict, 'Failed')
        assert(failed.result.failures.length >= 1)
        const failure = failed.result.failures[0]
        assert(failure.counterexample, `expected counterexample, got ${JSON.stringify(failure)}`)
        assert.equal(failure.clauseLocation?.uri, uri('math.zilp'))
        assert.equal(failure.programLocation?.uri, uri('math.zil'))

        const provePub = await wait(
          () =>
            published
              .slice(beforePub)
              .find(
                p => p.file === 'math.zilp' && p.diagnostics.some(d => d.source === 'zil-prove'),
              ),
          'zil-prove failure diagnostic on math.zilp',
        )
        const diag = provePub.diagnostics.find(d => d.source === 'zil-prove')
        assert(diag.message.includes('counterexample:'))
        assert(
          diag.relatedInformation?.some(r => r.location.uri === uri('math.zil')),
          `expected relatedInformation pointing into math.zil, got ${JSON.stringify(diag.relatedInformation)}`,
        )

        // Fix unsaved `math.zilp` -> old proof diagnostic clears immediately without automatic prover execution.
        const provesBeforeFix = proves.length
        const pubBeforeFix = published.length
        const statusBeforeFix = proofStatuses.length
        change('math.zilp', 2, GOOD_ZILP)
        await wait(
          () =>
            published
              .slice(pubBeforeFix)
              .find(
                p => p.file === 'math.zilp' && p.diagnostics.every(d => d.source !== 'zil-prove'),
              ),
          'cleared math.zilp proof diagnostic',
        )
        await wait(
          () => proofStatuses.slice(statusBeforeFix).find(s => s.status === 'Invalidated'),
          'Invalidated proofStatus after math.zilp edit',
        )
        assert.equal(proves.length, provesBeforeFix, 'editing .zilp must not auto-trigger prover')

        // L2 bounded check reports honest BoundedPass (NEVER Proved).
        const bounded = await request('zil/prove', {
          uri: uri('math.zilp'),
          level: 'bounded',
          solver: 'z3',
        })
        assert.equal(bounded.error, undefined)
        assert.equal(bounded.result.status, 'BoundedPass')
        assert.equal(bounded.result.verdict, 'BoundedPass')
        assert.equal(bounded.result.level, 'L2-bounded')
        assert(bounded.result.externalSolvers > 0)

        // Re-prove at L3 SMT explicitly -> Proved cleanly (reusing session VC cache from prior solve).
        const proved = await request('zil/prove', {
          uri: uri('math.zilp'),
          level: 'smt',
          solver: 'z3',
        })
        assert.equal(proved.error, undefined)
        assert.equal(proved.result.status, 'Proved')
        assert.equal(proved.result.verdict, 'Proved')
        assert.equal(proved.result.failures.length, 0)
        assert(proved.result.proverCalls > 0)
        assert(failed.result.externalSolvers > 0)
        checkDisk()
      },
      ['main.zil'],
    )
  },
)

test('unreachable target module under another entry is explicitly rejected and never falsely proved', async () => {
  const GOOD_MAIN = `pub fn ok_add(x: i64) -> i64 { return x + 1; }
#lemma ok_refl(a: i64) {
    ensures a == a
    #proof { refl }
}
pub fn main() -> i32 { if ok_add(1) == 2 { return 0; } return 1; }
`
  const BAD_ORPHAN = `pub fn bad_inc(x: i64) -> i64 { return x + 1; }
#spec bad_inc {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x + 2
}
pub fn main() -> i32 { if bad_inc(1) == 2 { return 0; } return 1; }
`
  await withServer(
    exe,
    {'good.zil': GOOD_MAIN, 'orphan.zil': BAD_ORPHAN},
    async ({open, jobs, wait, request, uri}) => {
      open('good.zil', GOOD_MAIN, 1)
      open('orphan.zil', BAD_ORPHAN, 1)
      await wait(() => jobs.find(j => j.kind === 'verify' && j.status === 'Success'), 'good.zil verify')

      // CodeLens on unreachable orphan.zil must not offer misleading prove lens under good.zil entry.
      const orphanLenses = await request('textDocument/codeLens', {
        textDocument: {uri: uri('orphan.zil')},
      })
      assert.equal(orphanLenses.error, undefined)
      assert.deepEqual(orphanLenses.result, [])

      // Explicit zil/prove on orphan.zil MUST be rejected, NEVER returning good.zil's Proved verdict.
      const orphanRes = await request('zil/prove', {
        uri: uri('orphan.zil'),
        level: 'smt',
        strict: true,
      })
      assert(orphanRes.error, `expected explicit rejection for unreachable orphan.zil, got ${JSON.stringify(orphanRes)}`)
      assert(orphanRes.error.message.includes('not reachable'))

      // Proving good.zil itself still succeeds cleanly.
      const goodRes = await request('zil/prove', {
        uri: uri('good.zil'),
        level: 'smt',
        strict: true,
      })
      assert.equal(goodRes.error, undefined)
      assert.equal(goodRes.result.status, 'Proved')
    },
    ['good.zil'],
  )
})

test(
  'disk .zilp drift invalidates proof on didSave and reusing a cancelled prove request ID succeeds 3/3',
  {skip: !hasZ3() && process.platform !== 'linux' ? 'z3 not installed on non-Linux runner' : false},
  async () => {
    const {writeFileSync} = await import('node:fs')
    await withServer(
      exe,
      {'main.zil': MAIN_ZIL, 'math.zil': MATH_ZIL, 'math.zilp': GOOD_ZILP},
      async ({open, save, jobs, proofStatuses, wait, request, startRequest, uri, path}) => {
        open('main.zil', MAIN_ZIL, 1)
        open('math.zil', MATH_ZIL, 1)
        await wait(() => jobs.find(j => j.kind === 'verify' && j.status === 'Success'), 'initial verify')

        // 1. Prove clean -> Proved.
        const ok1 = await request('zil/prove', {uri: uri('main.zil'), level: 'smt', solver: 'z3'})
        assert.equal(ok1.result?.status, 'Proved')

        // 2. Mutate disk `math.zilp` to failing contract WITHOUT opening it or sending watcher event.
        writeFileSync(path('math.zilp'), BAD_ZILP)
        const statusBeforeSave = proofStatuses.length
        save('main.zil')
        const inv = await wait(
          () => proofStatuses.slice(statusBeforeSave).find(s => s.status === 'Invalidated'),
          'Invalidated proofStatus on didSave after disk .zilp drift',
        )
        assert.equal(inv.reason, 'disk_drift')

        // Re-prove now detects the disk .zilp failure!
        const failed = await request('zil/prove', {uri: uri('main.zil'), level: 'smt', solver: 'z3'})
        assert.equal(failed.result?.status, 'Failed')

        // Restore disk math.zilp so withServer checkDisk() passes cleanly at teardown.
        writeFileSync(path('math.zilp'), GOOD_ZILP)
        save('main.zil')

        // 3. Cancel prove and IMMEDIATELY reuse the EXACT same request ID 3/3 times.
        const REUSED_ID = 7777
        for (let round = 0; round < 3; round++) {
          const first = startRequest('zil/prove', {uri: uri('main.zil'), level: 'smt', solver: 'z3'}, REUSED_ID)
          first.cancel()
          const r1 = await first.reply
          assert(r1.error || r1.result?.status === 'Proved')
          const second = startRequest('zil/prove', {uri: uri('main.zil'), level: 'smt', solver: 'z3'}, REUSED_ID)
          const r2 = await second.reply
          assert.equal(r2.error, undefined, `round ${round}: reused ID was spuriously cancelled: ${JSON.stringify(r2)}`)
          assert.equal(r2.result.status, 'Proved')
        }
      },
      ['main.zil'],
    )
  },
)
