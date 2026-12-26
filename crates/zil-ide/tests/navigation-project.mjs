// node navigation-project.mjs /path/to/zil-lsp
import assert from 'node:assert/strict'
import {chmodSync, mkdirSync, rmSync, statSync, symlinkSync, writeFileSync} from 'node:fs'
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
}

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
  await withServer(exe, {...files, [main]: files[main].replace('i32', 'bool')}, async s => {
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
