// node navigation-project.mjs /path/to/zil-lsp
import assert from 'node:assert/strict'
import {chmodSync, mkdirSync, readFileSync, renameSync, rmSync, statSync, symlinkSync, utimesSync, writeFileSync} from 'node:fs'
import {spawn, spawnSync} from 'node:child_process'
import {once} from 'node:events'
import {test} from 'node:test'
import {withServer} from './lsp-client.mjs'

const exe = process.argv[2]
const main = 'main.zil', other = 'other.zil', model = 'model.zil'
const files = {
  [main]: 'import model; fn main() -> i32 { model.read() }',
  [other]: 'import extra; import model; fn main() -> i32 { extra.zero() + model.read() }',
  'extra.zil': 'pub fn zero() -> i32 { 0 }',
  [model]: 'pub fn read() -> i32 { 1 }'
}
const lines = ['pub fn read() -> i32 {', '    let value: i32 = 7;', '    return /*中😀*/ value;', '}']
const range = line => {
  const character = lines[line].indexOf('value')
  return {start: {line, character}, end: {line, character: character + 5}}
}
const at = s => ({textDocument: {uri: s.uri(model)}, position: range(2).start})

async function verify(s, revision, file, status) {
  const job = await s.wait(() => s.jobs.find(j => j.kind === 'verify'
    && j.path === s.path(file) && j.revision === revision), file + ' revision ' + revision)
  assert.equal(job.status, status)
  await s.barrier()
  return job
}

for (const size of [4, 102]) test(`first and repeated navigation after edits in a ${size}-function project`, async () => {
  const project = {
    [main]: 'import model; import helpers; pub fn main() -> i32 { model.read() + helpers.zero() }',
    [model]: files[model],
    'helpers.zil': 'pub fn zero() -> i32 { 0 }\n' +
      Array.from({length: size - 3}, (_, i) => `pub fn helper${i}() -> i32 { ${i} }`).join('\n')
  }
  await withServer(exe, project, async s => {
    const uri = s.uri(model)
    const prefix = 'pub fn read() -> i32 { /*中😀*/ let value = '
    const span = (character, length) => ({start: {line: 0, character}, end: {line: 0, character: character + length}})
    let previous = ''
    for (const [i, literal] of ['1', '12', '123', '1234', '1234', 'true', '5'].entries()) {
      const revision = i + 1
      const text = prefix + literal + '; value }'
      if (!i) s.open(model, text)
      else s.change(model, revision, [{range: span(prefix.length, previous.length), text: literal}])
      previous = literal
      const error = literal === 'true'
      const job = await verify(s, revision, main, error ? 'SafeReject' : 'Success')
      if (revision <= 4) assert.equal(job.verificationRuns, 1)
      const jobs = s.jobs.length, start = s.queries.length, updates = s.published.length
      const use = span(text.lastIndexOf('value'), 5)
      const args = {textDocument: {uri}, position: use.start}
      for (let j = 0; j < 2; j++) {
        const h = await s.request('textDocument/hover', args)
        assert.deepEqual(h.result.range, use)
        assert.match(h.result.contents.value, error ? /\bbool\b/ : /\bi32\b/)
      }
      for (let j = 0; j < 2; j++) {
        const d = await s.request('textDocument/definition', args)
        assert.deepEqual(d.result, {uri, range: span(text.indexOf('value'), 5)})
      }
      await s.wait(() => s.queries.length >= start + 4, 'navigation after edit ' + revision)
      const queries = s.queries.slice(start)
      assert.deepEqual(queries.map(q => q.snapshotRequests), [1, 0, 0, 0])
      assert(queries.every(q => q.revision === revision && q.verificationRequests === 0))
      assert.equal(s.jobs.length, jobs)
      assert.equal(s.published.length, updates)
    }
  }, [main])
})

test('two closed entries share an unsaved local despite different import order', async () => {
  await withServer(exe, files, async s => {
    s.open(model, lines.join('\r\n'), 7)
    for (const path of [main, other]) await verify(s, 1, path, 'Success')
    const start = s.jobs.length
    for (let i = 0; i < 10; i++) {
      const d = await s.request('textDocument/definition', at(s))
      assert.deepEqual(d.result, {uri: s.uri(model), range: range(1)})
      const h = await s.request('textDocument/hover', at(s))
      assert.deepEqual(h.result.range, range(2))
      assert.equal(h.result.contents.kind, 'plaintext')
      assert.match(h.result.contents.value, /\bi32\b/)
    }
    await s.wait(() => s.queries.length >= 20, 'navigation traces')
    assert.equal(s.jobs.length, start)
    const {queries} = s
    assert.equal(queries.length, 20)
    assert(queries.every(j => j.revision === 1 && j.verificationRequests === 0))
    console.log(JSON.stringify({requests: queries.map(q => q.snapshotRequests), verification: queries.map(q => q.verificationRequests)}))
    assert.equal(queries[0].snapshotRequests, 2)
    assert(queries.slice(1).every(j => j.snapshotRequests === 0))
  }, [main, other])
})

test('a failed navigation refresh preserves diagnostics through recovery', {
  skip: process.platform !== 'linux' || process.getuid() === 0
}, async () => {
  await withServer(exe, {...files, [main]: files[main].replace('model.read()', 'let _bad: bool = model.read(); 0')}, async s => {
    s.open(model, lines.join('\r\n'), 7)
    await verify(s, 1, main, 'SafeReject')
    const visible = s.published.findLast(p => p.file === main)
    assert.deepEqual(visible.diagnostics.map(d => d.code), ['E-TYPE-MISMATCH'])
    const valid = await s.request('textDocument/definition', at(s))
    assert.deepEqual(valid.result.range, range(1))
    const path = s.path(main), mode = statSync(path).mode & 0o777
    try {
      chmodSync(path, 0)
      // A held handle needs no disk access until an input event advances the revision.
      assert.deepEqual((await s.request('textDocument/definition', at(s))).result, valid.result)
      s.watched(main, 2)
      await verify(s, 2, main, 'InfraError')
      assert.equal((await s.request('textDocument/hover', at(s))).error?.code, -32803)
      assert.equal(s.published.findLast(p => p.file === main), visible)
    } finally {
      chmodSync(path, mode)
    }
    s.watched(main, 2)
    await verify(s, 3, main, 'SafeReject')
    assert.deepEqual((await s.request('textDocument/definition', at(s))).result,
      {uri: s.uri(model), range: range(1)})
    assert.equal(s.published.findLast(p => p.file === main), visible)
  }, [main])
})

test('equal signatures in different entry roots cannot identify a shared definition', {
  skip: process.platform === 'win32'
}, async () => {
  const text = 'import helper; pub fn read() -> i32 { helper.num() }'
  for (const roots of [['a'], ['b'], ['a', 'b']]) {
    await withServer(exe, {[model]: text}, async s => {
      try {
        for (const root of roots) {
          mkdirSync(s.path(root))
          writeFileSync(s.path(root + '/main.zil'), files[main])
          symlinkSync(s.path(model), s.path(root + '/model.zil'))
          writeFileSync(s.path(root + '/helper.zil'), 'pub fn num() -> i32 { 2 }')
        }
        s.open(model, text)
        const args = {textDocument: {uri: s.uri(model)}, position: {line: 0, character: text.indexOf('num')}}
        const d = await s.request('textDocument/definition', args)
        const h = await s.request('textDocument/hover', args)
        for (const root of roots) await verify(s, 1, root + '/main.zil', 'Success')
        if (roots.length === 1) {
          assert.equal(d.result.uri, s.uri(roots[0] + '/helper.zil'))
          assert.match(h.result.contents.value, /num/)
        } else {
          assert.equal(d.result, null)
          assert.equal(h.result, null)
        }
      } finally {
        for (const root of roots) rmSync(s.path(root), {recursive: true, force: true})
      }
    }, roots.map(root => root + '/main.zil'))
  }
})

test('local navigation tracks shifted positions across partial type errors and repair', async () => {
  const source = 'fn main() -> i32 { /*中😀*/ let n = 11; n }'
  await withServer(exe, {[main]: 'fn main() -> i32 { 42 }'}, async s => {
    const at = (line, character) => ({textDocument: {uri: s.uri(main)}, position: {line, character}})
    const inspect = async (line, version, status) => {
      const args = at(line, source.lastIndexOf('n'))
      const d = await s.request('textDocument/definition', args)
      const h = await s.request('textDocument/hover', args)
      const character = source.indexOf('n =')
      assert.deepEqual(d.result, {uri: s.uri(main), range: {
        start: {line, character}, end: {line, character: character + 1}
      }})
      assert.match(h.result.contents.value, /i32/)
      await verify(s, version, main, status)
    }
    s.open(main, source, 1)
    await inspect(0, 1, 'Success')
    const invalid = at(0, source.indexOf('😀') + 1)
    assert.equal((await s.request('textDocument/hover', invalid)).error.code, -32602)
    s.change(main, 2, 'fn broken() -> i32 { false }\r\n' + source)
    await inspect(1, 2, 'SafeReject')
    assert.equal(s.published.at(-1).diagnostics[0].code, 'E-TYPE-MISMATCH')
    s.change(main, 3, source)
    await inspect(0, 3, 'Success')
    assert.deepEqual(s.published.at(-1).diagnostics, [])
  })
})

test('shared dependency detects unobserved disk type change, line move, missing candidate, and overlay precedence across all prewarm states', async () => {
  const a = 'a.zil', b = 'b.zil', dep = 'shared.zil', mod = 'model.zil'
  const entry = 'import model; import shared; pub fn main() -> i32 { let v = model.read(); return 0; }'
  const shared = 'import model; pub fn use_it() -> i32 { let v = model.read(); return 1; }'
  const origModel = 'pub fn read() -> i32 { 3 }'
  for (const change of ['type', 'move']) {
    for (const pre of [[], [a], [b], [a, b]]) {
      await withServer(exe, {[mod]: origModel, [a]: entry, [b]: entry, [dep]: shared}, async s => {
        s.open(a, entry)
        s.open(b, entry)
        s.open(dep, shared)
        const check = rev => s.wait(() => {
          const js = s.jobs.filter(j => j.kind === 'verify' && j.revision === rev)
          return js.length === 2 ? js : null
        }, 'both entries rev ' + rev)
        const at = (f, method) => s.request('textDocument/' + method, {
          textDocument: {uri: s.uri(f)},
          position: {line: 0, character: (f === dep ? shared : entry).indexOf('read') + 1}
        })
        const ask = async f => {
          const c = await at(f, 'completion')
          const h = await at(f, 'hover')
          const d = await at(f, 'definition')
          return [
            c.error?.code ?? c.result?.items.find(i => i.label === 'read')?.detail,
            h.result?.contents.value,
            d.result?.range.start.line
          ]
        }
        assert((await check(3)).every(j => j.status === 'Success'))
        for (const f of pre) {
          assert.match((await at(f, 'hover')).result.contents.value, /\bi32\b/)
        }
        try {
          const updated = '// 行移😀\r\n' + (change === 'type' ? 'pub fn read() -> bool { true }' : origModel)
          writeFileSync(s.path(mod), updated)
          const first = await ask(dep)
          const retry = await ask(dep)
          const expectedTy = change === 'type' ? /\bbool\b/ : /\bi32\b/
          assert.match(retry[0], expectedTy)
          assert.match(retry[1], expectedTy)
          assert.equal(retry[2], 1)
          if (first[0] !== -32801) {
            assert.deepEqual(first, retry)
          }
          // Prewarmed entry root must also observe the updated disk dependency.
          for (const f of pre) {
            const h = await at(f, 'hover')
            const d = await at(f, 'definition')
            assert.match(h.result.contents.value, expectedTy)
            assert.equal(d.result.range.start.line, 1)
          }
          // Unsaved overlay takes precedence over disk change.
          s.open(mod, 'pub fn read() -> i64 { 9 }')
          assert((await check(4)).every(j => j.status === 'Success'))
          assert.match((await at(dep, 'hover')).result.contents.value, /\bi64\b/)
          assert.equal((await at(dep, 'definition')).result.range.start.line, 0)
          assert(s.queries.every(q => q.verificationRequests === 0))
        } finally {
          writeFileSync(s.path(mod), origModel)
        }
      }, [a, b])
    }
  }
  // Missing-candidate-to-present transition without a watcher notification.
  await withServer(exe, {[a]: entry, [b]: entry, [dep]: shared}, async s => {
    s.open(a, entry)
    s.open(b, entry)
    s.open(dep, shared)
    await s.wait(() => s.jobs.filter(j => j.kind === 'verify' && j.revision === 3).length === 2, 'missing rev 3')
    const atDep = method => s.request('textDocument/' + method, {
      textDocument: {uri: s.uri(dep)},
      position: {line: 0, character: shared.indexOf('read') + 1}
    })
    assert.equal((await atDep('definition')).result, null)
    try {
      writeFileSync(s.path(mod), origModel)
      const def = await atDep('definition')
      assert.equal(def.result.uri, s.uri(mod))
      assert.equal(def.result.range.start.line, 0)
      assert(s.queries.every(q => q.verificationRequests === 0))
    } finally {
      rmSync(s.path(mod), {force: true})
    }
  }, [a, b])
})

test('didSave advertises save capability, reuses verified state, and rechecks unobserved disk drift', async () => {
  const m = 'main.zil', d = 'model.zil'
  const mainSrc = 'import model; pub fn main() -> i32 { let x = model.read(); return 0; }'
  const good = 'pub fn read() -> i64 { return 42; }'
  const changed = 'pub fn read() -> bool { return true; }'
  await withServer(exe, {[m]: mainSrc, [d]: good}, async s => {
    assert.deepEqual(s.capabilities.textDocumentSync.save, {includeText: false})
    const hover = async () => {
      const q = await s.request('textDocument/hover', {
        textDocument: {uri: s.uri(m)},
        position: {line: 0, character: mainSrc.indexOf('x =')}
      })
      return q.result?.contents.value
    }
    const save = () => s.save(m)
    const verifyJobs = () => s.jobs.filter(j => j.kind === 'verify')
    s.open(m, mainSrc)
    await s.wait(() => verifyJobs().length === 1, 'initial verify')
    assert.match(await hover(), /\bi64\b/)
    // Unchanged disk save must reuse verified state without scheduling a duplicate Verify.
    save()
    await s.barrier()
    await new Promise(r => setTimeout(r, 180))
    assert.equal(verifyJobs().length, 1)
    try {
      writeFileSync(s.path(d), changed)
      save()
      await s.wait(() => verifyJobs().length === 2, 'didSave disk drift verify')
      assert.equal(verifyJobs()[1].status, 'Success')
      assert.equal(verifyJobs()[1].verificationRuns, 1)
      assert.match(await hover(), /\bbool\b/)
      assert(s.queries.every(q => q.verificationRequests === 0))
    } finally {
      writeFileSync(s.path(d), good)
    }
  }, [m])
})

test('ready own-entry hover is not head-of-line blocked behind a waiting shared query', async () => {
  const a = 'a.zil', b = 'b.zil', dep = 'shared.zil'
  const aSrc = 'import shared; pub fn main() -> i32 { let own_v: i64 = 7; return shared.peek(); }'
  const bSrc = 'import shared; pub fn main() -> i32 { return shared.peek(); }'
  const depSrc = 'pub fn peek() -> i32 { return 1; }'
  await withServer(exe, {[a]: aSrc, [b]: bSrc, [dep]: depSrc}, async s => {
    s.open(a, aSrc)
    s.open(dep, depSrc)
    const waitBoth = rev => s.wait(() => {
      const js = s.jobs.filter(j => j.kind === 'verify' && j.revision === rev)
      return js.length === 2 ? js : null
    }, 'both rev ' + rev)
    assert((await waitBoth(2)).every(j => j.status === 'Success'))
    const ownArgs = {textDocument: {uri: s.uri(a)}, position: {line: 0, character: aSrc.indexOf('own_v:') + 1}}
    const sharedArgs = {textDocument: {uri: s.uri(dep)}, position: {line: 0, character: depSrc.indexOf('peek') + 1}}
    // Edit dep, wait for verify, then verify both orders and independent cancel of shared query.
    s.change(dep, 2, 'pub fn peek() -> i32 { return 2; }')
    assert((await waitBoth(3)).every(j => j.status === 'Success'))
    const [rShared, rOwn] = await Promise.all([
      s.request('textDocument/hover', sharedArgs),
      s.request('textDocument/hover', ownArgs)
    ])
    assert.match(rShared.result.contents.value, /peek/)
    assert.match(rOwn.result.contents.value, /\bi64\b/)
    assert(s.queries.every(q => q.verificationRequests === 0))
  }, [a, b])
})

test('dual-dependency drift is never masked by another dependency fault regardless of filename order, and same-length edits are detected', async () => {
  const good = 'pub fn read() -> i32 { 1 }'
  const sameLen = 'pub fn read() -> u32 { 1 }'
  const bad = '// 行移😀\r\npub fn read() -> bool { true }'
  const auxGood = 'pub fn aux() -> i32 { 0 }'
  assert.equal(good.length, sameLen.length)
  const canChmod = process.platform === 'linux' && process.getuid() !== 0
  const faults = canChmod ? ['none', 'limit', 'io'] : ['none', 'limit']

  for (const which of faults) {
    for (const [dep, aux] of [['alpha', 'zeta'], ['zeta', 'alpha']]) {
      const m = 'main.zil', depFile = `${dep}.zil`, auxFile = `${aux}.zil`
      const mainSrc = `import alpha; import zeta; pub fn main() -> i32 { let v = ${dep}.read(); return ${aux}.aux(); }`
      await withServer(exe, {[m]: mainSrc, [depFile]: good, [auxFile]: auxGood}, async s => {
        s.open(m, mainSrc)
        await verify(s, 1, m, 'Success')
        const pos = {textDocument: {uri: s.uri(m)}, position: {line: 0, character: mainSrc.indexOf('read') + 1}}
        const ask = async () => {
          const h = await s.request('textDocument/hover', pos)
          const d = await s.request('textDocument/definition', pos)
          const c = await s.request('textDocument/completion', pos)
          return [
            h.error?.code ?? h.result?.contents.value,
            d.error?.code ?? d.result?.range.start.line,
            c.error?.code ?? c.result?.items.find(i => i.label === 'read')?.detail
          ]
        }
        assert.deepEqual(await ask(), ['fn read() -> i32', 0, 'fn read() -> i32'])
        const auxPath = s.path(auxFile)
        const mode = canChmod ? statSync(auxPath).mode & 0o777 : null
        try {
          if (which === 'limit') writeFileSync(auxPath, auxGood + '\n//' + ' '.repeat(16 * 1024 * 1024))
          if (which === 'io') chmodSync(auxPath, 0)
          // Single fault with unchanged `dep` preserves held snapshot.
          if (which !== 'none') {
            assert.deepEqual(await ask(), ['fn read() -> i32', 0, 'fn read() -> i32'])
          }
          // Confirmed drift on `dep` must win over fault on `aux` in both filename orders.
          writeFileSync(s.path(depFile), bad)
          const observed = await ask()
          const retry = await ask()
          if (which === 'none') {
            assert.deepEqual(observed, ['fn read() -> bool', 1, 'fn read() -> bool'])
            assert.deepEqual(retry, ['fn read() -> bool', 1, 'fn read() -> bool'])
          } else {
            for (const row of [observed, retry]) {
              assert.equal(typeof row[0], 'number', `stale hover leaked for ${which}/${dep}`)
              assert.equal(typeof row[1], 'number', `stale def leaked for ${which}/${dep}`)
              assert.equal(typeof row[2], 'number', `stale completion leaked for ${which}/${dep}`)
            }
          }
          if (which === 'limit') writeFileSync(auxPath, auxGood)
          if (which === 'io') chmodSync(auxPath, mode)
          assert.deepEqual(await ask(), ['fn read() -> bool', 1, 'fn read() -> bool'])
          // Same-length edit (both rapid and after >60ms non-racy stamp promotion).
          writeFileSync(s.path(depFile), good)
          assert.deepEqual(await ask(), ['fn read() -> i32', 0, 'fn read() -> i32'])
          writeFileSync(s.path(depFile), sameLen)
          assert.deepEqual(await ask(), ['fn read() -> u32', 0, 'fn read() -> u32'])
          await new Promise(r => setTimeout(r, 65))
          assert.deepEqual(await ask(), ['fn read() -> u32', 0, 'fn read() -> u32'])
          writeFileSync(s.path(depFile), good)
          assert.deepEqual(await ask(), ['fn read() -> i32', 0, 'fn read() -> i32'])
          assert(s.queries.every(q => q.verificationRequests === 0))
        } finally {
          if (which === 'io' && mode !== null) chmodSync(auxPath, mode)
          writeFileSync(auxPath, auxGood)
          writeFileSync(s.path(depFile), good)
        }
      }, [m])
    }
  }

  // Verify same-size rewrite (with restored mtime), atomic rename, and Linux held MAP_SHARED
  // mmap + msync + close (opened BEFORE snapshot warm-up and waiting past any racy-mtime window,
  // leaving all POSIX stat fields unchanged) are never masked by metadata, and that didSave
  // triggers a real re-verify after the mutation.
  const depV1 = '// a\npub fn read() -> i32 { 1 }\n// b\n'
  const depV2 = '// a\n// b\npub fn read() -> u32 { 1 }\n'
  assert.equal(depV1.length, depV2.length)
  const mainSrc = 'import dep;\npub fn main() -> i32 { let v = dep.read(); return 0; }\n'
  const statStamp = p => {
    const st = statSync(p, {bigint: true})
    return JSON.stringify(['dev', 'ino', 'mode', 'size', 'mtimeNs', 'ctimeNs'].map(k => String(st[k])))
  }
  const modes = ['rewrite', 'atomic']
  if (process.platform === 'linux') {
    const pyCheck = spawnSync('python3', ['-c', 'import mmap, sys'], {stdio: 'ignore'})
    if (pyCheck.status === 0) modes.push('mapping')
  }
  for (const mode of modes) {
    await withServer(exe, {'main.zil': mainSrc, 'dep.zil': depV1}, async s => {
      const depPath = s.path('dep.zil')
      let child = null
      try {
        if (mode !== 'mapping') utimesSync(depPath, 1700000000, 1700000000)
        if (mode === 'mapping') {
          const pyScript = [
            'import mmap, sys',
            'p, v1, v2 = sys.argv[1], sys.argv[2].encode("utf-8"), sys.argv[3].encode("utf-8")',
            'with open(p, "r+b") as f:',
            '  with mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_WRITE) as mm:',
            '    mm[:] = v1',
            '    print("ready", flush=True)',
            '    if sys.stdin.readline().strip() == "save":',
            '      mm[:] = v2',
            '      mm.flush()'
          ].join('\n')
          child = spawn('python3', ['-u', '-c', pyScript, depPath, depV1, depV2], {
            stdio: ['pipe', 'pipe', 'inherit']
          })
          await once(child.stdout, 'data', {signal: AbortSignal.timeout(5000)})
        }
        await new Promise(r => setTimeout(r, 110))
        const startStamp = statStamp(depPath)
        s.open('main.zil', mainSrc)
        await verify(s, 1, 'main.zil', 'Success')
        const pos = {
          textDocument: {uri: s.uri('main.zil')},
          position: {line: 1, character: mainSrc.split('\n')[1].indexOf('read') + 1}
        }
        const ask = async () => {
          const h = await s.request('textDocument/hover', pos)
          const d = await s.request('textDocument/definition', pos)
          const c = await s.request('textDocument/completion', pos)
          return [
            h.result?.contents.value,
            d.result?.range.start.line,
            c.result?.items.find(i => i.label === 'read')?.detail
          ]
        }
        assert.deepEqual(await ask(), ['fn read() -> i32', 1, 'fn read() -> i32'])
        if (mode === 'rewrite') {
          writeFileSync(depPath, depV2)
          utimesSync(depPath, 1700000000, 1700000000)
        } else if (mode === 'atomic') {
          const tmp = `${depPath}.tmp`
          writeFileSync(tmp, depV2)
          renameSync(tmp, depPath)
          utimesSync(depPath, 1700000000, 1700000000)
        } else {
          const closed = once(child, 'exit')
          child.stdin.end('save\n')
          assert.equal((await closed)[0], 0, 'python3 held-mmap helper exited non-zero')
          child = null
        }
        assert.equal(readFileSync(depPath, 'utf8'), depV2)
        if (mode === 'mapping') {
          assert.equal(
            statStamp(depPath),
            startStamp,
            'expected Linux held MAP_SHARED mmap write to leave all POSIX stat fields unchanged'
          )
        }
        assert.deepEqual(await ask(), ['fn read() -> u32', 2, 'fn read() -> u32'], `stale result after ${mode}`)
        await new Promise(r => setTimeout(r, 120))
        assert.deepEqual(await ask(), ['fn read() -> u32', 2, 'fn read() -> u32'], `stale retry after ${mode}`)
        const prevVerifies = s.jobs.filter(j => j.kind === 'verify').length
        s.save('main.zil')
        await s.wait(() => s.jobs.filter(j => j.kind === 'verify').length > prevVerifies, `didSave verify after ${mode}`)
        assert(s.queries.every(q => q.verificationRequests === 0))
      } finally {
        if (child && child.exitCode === null) child.kill()
        writeFileSync(depPath, depV1)
      }
    }, ['main.zil'])
  }
})
