// node multifile.mjs /path/to/zil-lsp [--fallback]
// Default requires joint semantic verification. --fallback tests syntax-only isolation.
import assert from 'node:assert/strict'
import {chmodSync, renameSync, statSync} from 'node:fs'
import {setTimeout as delay} from 'node:timers/promises'
import {withServer} from './lsp-client.mjs'

const [, , exe, mode] = process.argv
assert(exe && (!mode || mode === '--fallback'))
const main = 'main.zil', other = 'other.zil', model = 'model.zil'
const disk = {
  'Zil.toml': '[package]\nroot = "main.zil"\ntests = ["other.zil"]\n',
  [main]: 'import model;\r\nfn main() -> i32 { /*中😀*/ model.read() }\r\n',
  [other]: 'import extra;\nimport model;\nfn main() -> i32 { extra.zero() + model.read() }',
  'extra.zil': 'pub fn zero() -> i32 { 0 }',
  [model]: 'pub fn read() -> i32 { 42 }'
}
const good = 'pub fn read() -> i32 { 12 }'
const bool = 'pub fn read() -> bool { /*雪🌐*/ true }'
const bad = bool.replace('bool', 'i32')
const syntax = 'pub fn read() -> i32 { let x = ; 1 }'
const mismatch = 'E-TYPE-MISMATCH', parseError = 'E-PARSE-EXPRESSION'
const latest = (s, file) => s.published.findLast(p => p.file === file)
const cases = []

async function fallback() {
  await withServer(exe, {[main]: disk[main], [model]: disk[model]}, async s => {
    s.open(main, 'fn main() -> i32 { false }')
    await s.wait(() => s.jobs.some(j => j.kind === 'verify')
      && latest(s, main)?.diagnostics[0]?.code === mismatch)
    const start = s.jobs.length
    s.open(model, syntax, 2)
    await s.wait(() => latest(s, model)?.diagnostics[0]?.code === parseError, 'dependency syntax')
    assert.equal(latest(s, model).version, 2)
    await s.wait(() => latest(s, main)?.diagnostics.length === 0, 'standalone withdrawal')
    s.change(model, 3, bad)
    await s.wait(() => latest(s, model)?.version === 3)
    s.watched(model, 2)
    const from = s.published.length
    for (let version = 4; version < 16; version++) s.change(model, version, good)
    s.change(model, 16, syntax)
    const last = await s.wait(() => s.jobs.find(j => j.kind === 'parse' && j.version === 16), 'latest Parse')
    assert.equal(last.path, s.path(model))
    assert.equal(last.revision, 17)
    await delay(200)
    await s.barrier()
    assert(s.jobs.slice(start).every(j => j.kind === 'parse'))
    const visible = s.published.slice(from).filter(p => p.diagnostics.length)
    assert.deepEqual(visible.map(p => [p.file, p.version, p.diagnostics[0].code]), [[model, 16, parseError]])
    s.checkDisk()
    s.close(model)
    await s.barrier()
    assert.deepEqual(latest(s, model).diagnostics, [])
    await s.wait(() => latest(s, main)?.diagnostics[0]?.code === mismatch, 'restored single-file Verify')
    cases.push({name: 'standalone restoration', jobs: s.jobs, logs: s.logs})
  })
}

async function independentEntries() {
  const files = {[main]: 'fn main() -> i32 { 1 }', [other]: disk[main], [model]: disk[model]}
  await withServer(exe, files, async s => {
    let revision = 0, start = 0
    async function check(status, expected) {
      revision++
      for (const file of [main, other]) {
        const job = await s.wait(() => s.jobs.find(j => j.kind === 'verify'
          && j.revision === revision && j.path === s.path(file)), file + ' revision ' + revision)
        assert.equal(job.status, file === main ? 'Success' : status)
        if (job.status === 'InfraError') assert.equal(job.outcome, 'Failed(InfraError)')
      }
      await s.barrier()
      const updates = s.published.slice(start).filter(p => p.file === model)
      start = s.published.length
      const visible = latest(s, model)
      assert.equal(visible.version, status === 'Success' ? 8 : 7)
      assert.deepEqual(visible.diagnostics.map(d => d.code), status === 'Success' ? [] : [mismatch])
      if (expected !== undefined) assert.equal(updates.length, expected, 'revision ' + revision)
    }
    s.open(model, bad, 7)
    await check('SafeReject')
    s.open(main, files[main])
    await check('SafeReject', 0)
    s.close(main)
    await check('SafeReject', 0)
    if (process.platform === 'linux' && process.getuid() !== 0) {
      const path = s.path(other), permissions = statSync(path).mode & 0o777
      try {
        chmodSync(path, 0)
        s.watched(other, 2)
        await check('InfraError', 0)
        s.open(main, files[main])
        await check('InfraError', 0)
      } finally {
        chmodSync(path, permissions)
      }
      s.watched(other, 2)
      await check('SafeReject', 0)
    }
    s.change(model, 8, good)
    await check('Success', 1)
    cases.push({name: 'independent entry transitions', jobs: s.jobs, published: s.published})
  }, [main, other])
}

async function diskErrors() {
  await withServer(exe, {...disk, [model]: bad}, async s => {
    s.open(main, disk[main])
    async function onDisk(revision) {
      await s.wait(() => s.jobs.some(j => j.revision === revision && j.kind === 'verify' && j.outcome === 'Complete'))
      await s.barrier()
      const p = latest(s, model)
      assert.equal(p.version, undefined)
      assert.equal(p.diagnostics[0].code, mismatch)
      assert.equal(p.diagnostics[0].range.start.character, bad.indexOf('true'))
    }
    await onDisk(2)
    s.open(model, good)
    await s.wait(() => s.jobs.some(j => j.revision === 3 && j.kind === 'verify' && j.status === 'Success'))
    await s.barrier()
    assert.deepEqual(latest(s, model).diagnostics, [])
    s.close(model)
    await onDisk(4)
    s.close(main)
    await s.barrier()
    assert.deepEqual(latest(s, model).diagnostics, [])
    cases.push({name: 'manifest entries and unopened disk error', jobs: s.jobs, published: s.published})
  })
}

// A clean parse or an old Verify on the unchanged entry is insufficient.
async function inspect(s, docs, revision, entries, expected, missing) {
  for (const file of entries) {
    const job = await s.wait(() => s.jobs.find(j => j.kind === 'verify' && j.path === s.path(file)
      && j.revision === revision && (j.version ?? undefined) === docs.get(file)?.version), 'joint Verify ' + file + ' revision ' + revision)
    assert.equal(job.cancelled, false)
    assert.equal(job.outcome, 'Complete')
    assert.equal(job.status, expected ? 'SafeReject' : 'Success')
    if (!expected) assert.equal(job.verificationRuns, 1)
  }
  await s.barrier()
  const items = []
  for (const file of new Set(s.published.map(p => p.file))) {
    const p = latest(s, file)
    if (p.diagnostics.length) assert.equal(p.version, docs.get(file)?.version)
    for (const {code, range, severity, message, relatedInformation = []} of p.diagnostics) {
      const related = relatedInformation.map(r => {
        const source = [...new Set([...docs.keys(), ...Object.keys(disk)])].find(f => s.uri(f) === r.location.uri)
        assert(source, 'unrecognized related source ' + r.location.uri)
        return {file: source, range: r.location.range, message: r.message}
      })
      items.push({file, code, range, severity, message: message.replaceAll(s.path('.'), '<project>'), related})
    }
  }
  assert.deepEqual(items.map(d => d.file), expected ? [expected] : [])
  if (expected) {
    const {code, range, severity, message} = items[0]
    assert.equal(severity, 1)
    assert(code && message)
    if (missing) assert(['E-CT-ORIGINAL', 'E-IMPORT-NOT-FOUND'].includes(code))
    else assert.equal(code, mismatch)
    const line = expected === main && !missing ? 1 : 0
    const token = missing ? 'import model;' : expected === main ? 'model.read()' : 'true'
    const character = (docs.get(expected)?.text ?? disk[expected]).split('\n')[line].indexOf(token)
    assert.deepEqual(range, {start: {line, character}, end: {line, character: character + token.length}})
  }
  return items
}

async function project(entries, scenario) {
  const missing = scenario === 'missing'
  const initial = {...disk}
  if (missing) {
    initial.pending = initial[model]
    delete initial[model]
  }
  await withServer(exe, initial, async s => {
    const docs = new Map()
    let revision = 1 // Initial project configuration.
    function open(file, text) {
      s.open(file, text)
      docs.set(file, {text, version: 1})
      revision++
    }
    function close(file) {
      s.close(file)
      docs.delete(file)
      revision++
    }
    function edit(text, edits = text) {
      const doc = docs.get(model)
      s.change(model, ++doc.version, edits)
      doc.text = text
      revision++
    }
    async function check(name, expected, files = initial) {
      const current = await inspect(s, docs, revision, entries, expected, missing)
      s.checkDisk(files)
      // A separate process starts from the same disk fixtures plus the current unsaved buffers.
      const cold = await withServer(exe, files, async fresh => {
        for (const [file, doc] of docs) fresh.open(file, doc.text, doc.version)
        return inspect(fresh, docs, docs.size + 1, entries, expected, missing)
      }, entries)
      assert.deepEqual(current, cold)
      cases.push({name, revision, current, cold})
    }
    if (scenario === 'closed') {
      open(model, bad)
      await check('only the unsaved dependency is open', model)
      edit(good)
      await check('repaired with entry closed')
      edit(bool)
      await check('unversioned disk entry mismatch', main)
      open(main, 'fn main() -> i32 { 0 }')
      await check('entry buffer overrides disk')
      close(main)
      await check('closed entry reads disk again', main)
      close(model)
      await s.barrier()
      assert.deepEqual(latest(s, main).diagnostics, [])
      return
    }
    for (const file of entries) open(file, disk[file])
    if (missing) {
      await check('missing candidate', main)
      open(model, good)
      await check('candidate in memory')
      close(model)
      await check('missing again', main)
      // Only move a pre-existing disk fixture, never the buffer being edited.
      renameSync(s.path('pending'), s.path(model))
      try {
        s.watched(model, 1)
        revision++
        await check('disk candidate created', undefined, disk)
      } finally {
        renameSync(s.path(model), s.path('pending'))
      }
      s.watched(model, 3)
      revision++
      await check('disk candidate removed', main)
      return
    }
    open(model, good)
    if (entries.length === 1) {
      await check('initial')
      edit(bool)
      await check('unchanged importer', main)
      const character = bool.indexOf('bool')
      edit(bad, [{range: {start: {line: 0, character}, end: {line: 0, character: character + 4}}, text: 'i32'}])
      await check('dependency type mismatch', model)
      edit(good)
      await check('repaired')
    }
    const from = s.published.length
    for (let i = 0; i < 12; i++) edit(i === 11 ? bad : good)
    await check(entries.length === 1 ? 'rapid changes' : 'two producers one diagnostic', model)
    const nonempty = s.published.slice(from).filter(p => p.diagnostics.length)
    assert.deepEqual(nonempty.map(p => [p.file, p.version]), [[model, docs.get(model).version]])
    close(model)
    await check('restored disk dependency')
    open(model, bad)
    await check('reopened version one', model)
  }, entries)
}

let error
try {
  if (mode) {
    await fallback()
  } else {
    await project([main])
    await project([main, other])
    await project([main], 'missing')
    await diskErrors()
    await project([main], 'closed')
    await independentEntries()
  }
} catch (e) {
  error = e.stack
  process.exitCode = 1
}
console.log(JSON.stringify({scope: mode ? 'syntax fallback' : 'joint semantics', ok: !error, cases, error}, null, 2))
