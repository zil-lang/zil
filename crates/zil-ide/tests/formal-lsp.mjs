// node crates/zil-ide/tests/formal-lsp.mjs /path/to/zil-lsp [/path/to/zil]
// Real stdio integration tests for Track F Wave F-B3 (#302-isolated formal LSP).
import assert from 'node:assert/strict'
import {execFileSync, spawn} from 'node:child_process'
import {mkdtempSync, realpathSync, rmSync, unlinkSync, writeFileSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {join, resolve} from 'node:path'
import {test} from 'node:test'
import {setTimeout as delay} from 'node:timers/promises'
import {pathToFileURL} from 'node:url'

const exe = process.argv[2]
const cliExe = process.argv[3] ?? null
assert(exe, 'usage: node formal-lsp.mjs /path/to/zil-lsp [/path/to/zil]')

async function withFormalServer(initialFiles, run, {entries = [], extraEnv = {}} = {}) {
  const root = realpathSync.native(mkdtempSync(join(tmpdir(), 'zil-formal-lsp-')))
  const path = file => join(root, file)
  const uri = file => pathToFileURL(path(file)).href
  const jobs = [], logs = [], replies = new Map()
  let id = 0, stderr = '', buffer = Buffer.alloc(0), child, closed, failure
  const guard = f => data => {
    try { f(data) } catch (e) { failure ??= e }
  }
  const send = message => {
    const body = Buffer.from(JSON.stringify({jsonrpc: '2.0', ...message}))
    child.stdin.write(Buffer.concat([Buffer.from('Content-Length: ' + body.length + '\r\n\r\n'), body]))
  }
  const wait = async (pred, label = 'response', timeoutMs = 15000) => {
    const until = performance.now() + timeoutMs
    for (;;) {
      if (failure) throw failure
      const value = pred()
      if (value) return value
      if (child.exitCode !== null || child.signalCode || performance.now() > until) {
        throw Error('Missing ' + label + ' ' + JSON.stringify({lastJob: jobs.at(-1), lastLog: logs.at(-1)}))
      }
      await delay(5)
    }
  }
  const startRequest = (method, params = null, key = ++id) => {
    replies.delete(key)
    send({id: key, method, params})
    return {
      id: key,
      reply: wait(() => replies.get(key), method),
      cancel: () => send({method: '$/cancelRequest', params: {id: key}}),
    }
  }
  const request = (method, params) => startRequest(method, params).reply
  const open = (file, text, version = 1) => send({
    method: 'textDocument/didOpen',
    params: {textDocument: {uri: uri(file), languageId: 'zil', version, text}},
  })
  const change = (file, version, text) => send({
    method: 'textDocument/didChange',
    params: {textDocument: {uri: uri(file), version}, contentChanges: [{text}]},
  })
  try {
    for (const [file, text] of Object.entries(initialFiles)) {
      writeFileSync(path(file), text)
    }
    child = spawn(resolve(exe), [], {
      cwd: root,
      env: {...process.env, ZIL_LSP_TRACE: '1', ...extraEnv},
    })
    closed = new Promise(res => child.once('close', (code, signal) => res([code, signal])))
    child.on('error', err => { failure ??= err })
    child.stdin.on('error', err => { failure ??= err })
    child.stderr.setEncoding('utf8').on('data', guard(chunk => {
      const lines = (stderr + chunk).split('\n')
      stderr = lines.pop()
      for (const line of lines) {
        if (!line.trim()) continue
        const ev = JSON.parse(line)
        if (ev.kind) jobs.push(ev)
      }
    }))
    child.stdout.on('data', guard(chunk => {
      buffer = Buffer.concat([buffer, chunk])
      for (;;) {
        const i = buffer.indexOf('\r\n\r\n')
        if (i < 0) return
        const size = Number(/^Content-Length:\s*(\d+)/im.exec(buffer.subarray(0, i).toString())[1])
        const end = i + 4 + size
        if (buffer.length < end) return
        const msg = JSON.parse(buffer.subarray(i + 4, end))
        buffer = buffer.subarray(end)
        if (msg.method === 'window/logMessage') logs.push(msg.params.message)
        else if (msg.id !== undefined) {
          assert(!replies.has(msg.id), 'duplicate response for ' + msg.id)
          replies.set(msg.id, msg)
        }
      }
    }))
    const init = await request('initialize', {
      rootUri: uri(''),
      workspaceFolders: [{uri: uri(''), name: 'formal-probe'}],
      capabilities: {textDocument: {publishDiagnostics: {versionSupport: true}}},
      initializationOptions: entries.length ? {zil: {entries: entries.map(uri)}} : undefined,
    })
    assert(init.result.capabilities)
    send({method: 'initialized', params: {}})
    await run({open, change, request, startRequest, wait, jobs, path, uri})
    assert.equal((await request('shutdown')).result, null)
    send({method: 'exit', params: null})
    assert.deepEqual(await Promise.race([closed, delay(5000, null, {ref: false})]), [0, null])
    if (failure) throw failure
  } finally {
    if (child && child.exitCode === null && !child.signalCode) child.kill('SIGKILL')
    if (closed) await closed
    rmSync(root, {recursive: true, force: true})
  }
}

test('ordinary project spawns ZERO proof worker and calls ZERO solvers', async () => {
  const main = 'pub fn add(x: i64) -> i64 { return x + 1; }\npub fn main() -> i32 { return 0; }\n'
  await withFormalServer({'main.zil': main}, async s => {
    s.open('main.zil', main, 1)
    const v = await s.wait(() => s.jobs.find(j => j.kind === 'verify' && j.status === 'Success'), 'verify')
    assert.equal(v.proverCalls, 0)
    assert.equal(v.externalSolvers, 0)

    const status = await s.request('zil/proveStatus', {})
    assert.equal(status.result.featureEnabled, true)
    assert.equal(status.result.workerSpawned, false, 'ordinary LSP session MUST NOT spawn zil-formal worker')
    assert.equal(status.result.inflight, false)
    assert.equal(status.result.lastVerdict, null)
  })
})

test('zil/prove matches CLI parity and reflects unsaved overlays + unopened .zilp sidecars', async () => {
  const mainZil = `pub fn inc_pos(x: i64) -> i64 {
    return x + 1;
}

pub fn main() -> i32 {
    return 0;
}
`
  const goodZilp = `#spec inc_pos {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x + 1 && result > 0
}
`
  await withFormalServer({'main.zil': mainZil}, async s => {
    s.open('main.zil', mainZil, 1)
    await s.wait(() => s.jobs.find(j => j.kind === 'verify' && j.status === 'Success'), 'verify')

    // 1. Without `.zilp` on disk -> NoGoals.
    const r0 = await s.request('zil/prove', {
      textDocument: {uri: s.uri('main.zil')},
      policy: 'strict-hybrid',
    })
    assert.equal(r0.result.verdict, 'NoGoals')
    assert.equal(r0.result.stale, false)
    assert.deepEqual(r0.result.sidecarFiles, [])

    // 2. Unopened `.zilp` appears on disk -> picked up on demand -> Proved!
    writeFileSync(s.path('main.zilp'), goodZilp)
    const r1 = await s.request('zil/prove', {
      textDocument: {uri: s.uri('main.zil')},
      policy: 'strict-hybrid',
    })
    assert.equal(r1.result.verdict, 'Proved', JSON.stringify(r1.result))
    assert.equal(r1.result.policy, 'strict-hybrid')
    assert.equal(r1.result.stale, false)
    assert.equal(r1.result.sidecarFiles.length, 1)
    assert(r1.result.obligations.length > 0)

    // Optional CLI parity check when zil binary is supplied.
    if (cliExe) {
      const cliOut = execFileSync(cliExe, [
        'prove', s.path('main.zil'), '--policy', 'strict-hybrid', '--json',
      ], {encoding: 'utf8'})
      const cliJson = JSON.parse(cliOut)
      assert.equal(r1.result.verdict, cliJson.verdict)
      assert.equal(r1.result.policy, cliJson.policy)
      assert.equal(r1.result.obligations.length, cliJson.trust_ledger.obligations.length)
    }

    // 3. Unopened `.zilp` disappears from disk -> status immediately invalidated as Stale,
    //    and next `zil/prove` reports NoGoals!
    unlinkSync(s.path('main.zilp'))
    const stAfterDel = await s.request('zil/proveStatus', {})
    assert.equal(stAfterDel.result.stale, true, 'removing unopened .zilp MUST invalidate status')
    assert.equal(stAfterDel.result.lastVerdict, 'Stale')

    const rAfterDel = await s.request('zil/prove', {
      textDocument: {uri: s.uri('main.zil')},
      policy: 'strict-hybrid',
    })
    assert.equal(rAfterDel.result.verdict, 'NoGoals')
    assert.deepEqual(rAfterDel.result.sidecarFiles, [])

    // 4. Unsaved `.zilp` overlay in editor (never written to disk!) with false postcondition -> Refuted!
    const badZilp = `#spec inc_pos {
    requires 0 <= x && x < 100
    no_trap
    ensures result < x
}
`
    s.open('main.zilp', badZilp, 1)
    const rBad = await s.request('zil/prove', {
      textDocument: {uri: s.uri('main.zil')},
      policy: 'strict-hybrid',
    })
    assert.equal(rBad.result.verdict, 'Refuted', JSON.stringify(rBad.result))
    assert.equal(rBad.result.stale, false)
  })
})

test('Item 12 editor race: provider edit while proving rejects late reply as Stale', async () => {
  const providerV1 = `pub fn bump(x: i64) -> i64 {
    return x + 1;
}

#spec bump {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x + 1
}
`
  const providerV2Broken = `pub fn bump(x: i64) -> i64 {
    return x - 1;
}

#spec bump {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x + 1
}
`
  const mainZil = `import provider;

pub fn call_bump(x: i64) -> i64 {
    return provider.bump(x);
}

#spec call_bump {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x + 1
}

pub fn main() -> i32 {
    return 0;
}
`
  await withFormalServer(
    {'main.zil': mainZil, 'provider.zil': providerV1},
    async s => {
      s.open('main.zil', mainZil, 1)
      s.open('provider.zil', providerV1, 1)
      await s.wait(() => s.jobs.find(j => j.kind === 'verify' && j.status === 'Success'), 'verify')

      // Start `zil/prove` while worker has a deterministic late-reply window.
      const pendingProve = s.startRequest('zil/prove', {
        textDocument: {uri: s.uri('main.zil')},
        policy: 'strict-hybrid',
      })
      // Edit provider while proof is running / before late reply reaches event loop.
      await delay(30)
      s.change('provider.zil', 2, providerV2Broken)

      const resp = await pendingProve.reply
      assert.equal(resp.result.verdict, 'Stale', 'late reply after provider edit MUST be Stale, NEVER Proved: ' + JSON.stringify(resp))
      assert.equal(resp.result.stale, true)

      const st = await s.request('zil/proveStatus', {})
      assert.equal(st.result.stale, true)
      assert.equal(st.result.lastVerdict, 'Stale')
    },
    {
      entries: ['main.zil'],
      extraEnv: {ZIL_LSP_FORMAL_TEST_LATE_REPLY_MS: '200'},
    },
  )
})

test('cooperative cancellation via $/cancelRequest aborts in-flight zil/prove', async () => {
  const mainZil = `pub fn inc(x: i64) -> i64 { return x + 1; }
#spec inc {
    requires 0 <= x && x < 100
    no_trap
    ensures result == x + 1
}
pub fn main() -> i32 { return 0; }
`
  await withFormalServer(
    {'main.zil': mainZil},
    async s => {
      s.open('main.zil', mainZil, 1)
      await s.wait(() => s.jobs.find(j => j.kind === 'verify' && j.status === 'Success'), 'verify')

      const req = s.startRequest('zil/prove', {
        textDocument: {uri: s.uri('main.zil')},
        policy: 'strict-hybrid',
      })
      await delay(25)
      req.cancel()
      const resp = await req.reply
      assert.equal(resp.error?.code, -32800, '$/cancelRequest must yield RequestCanceled (-32800): ' + JSON.stringify(resp))
    },
    {
      extraEnv: {ZIL_LSP_FORMAL_TEST_DELAY_MS: '400'},
    },
  )
})
