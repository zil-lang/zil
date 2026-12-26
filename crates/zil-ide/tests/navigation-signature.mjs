// node navigation-signature.mjs /path/to/zil-lsp
// Run separately until incremental indexes agree with a cold process.
import assert from 'node:assert/strict'
import {test} from 'node:test'
import {withServer} from './lsp-client.mjs'

const exe = process.argv[2]
const main = 'main.zil', model = 'model.zil', helpers = 'helpers.zil'
const root = 'import model; import helpers; pub fn main() -> i32 { let value = model.read(); return helpers.zero(); }'
const original = 'pub fn read() -> i32 { 1 }'
const repaired = 'pub fn read() -> i32 { 2 }'
const library = 'pub fn zero() -> i32 { 0 }\n' +
  Array.from({length: 99}, (_, i) => `pub fn helper${i}() -> i32 { ${i} }`).join('\n')
const files = {[main]: root, [model]: original, [helpers]: library}
const position = {line: 0, character: root.indexOf('value')}

async function inspect(s, revision, status) {
  if (status) {
    const check = await s.wait(() => s.jobs.find(j => j.kind === 'verify' && j.revision === revision))
    assert.equal(check.status, status)
  }
  const index = s.queries.length
  const args = {textDocument: {uri: s.uri(main)}, position}
  const hover = await s.request('textDocument/hover', args)
  assert(!hover.error, JSON.stringify(hover.error))
  const trace = await s.wait(() => s.queries[index])
  assert.equal(trace.revision, revision)
  assert.equal(trace.verificationRequests, 0)
  assert.deepEqual(hover.result.range.start, position)
  return hover.result
}

async function finalHover(mode, other) {
  return withServer(exe, files, async s => {
    s.open(main, root, 1)
    if (mode !== 'cold') {
      s.open(model, original, 1)
      assert.match((await inspect(s, 2, 'Success')).contents.value, /\bi32\b/)
      const partial = mode === 'partial'
      s.change(model, 2, partial ? 'pub fn read() -> bool { 1 }' : 'pub fn read() -> bool { true }')
      const middle = await inspect(s, 3, mode === 'early' ? null : partial ? 'SafeReject' : 'Success')
      assert.match(middle.contents.value, /\bbool\b/)
      s.change(model, 3, other ? original : repaired)
    } else {
      s.open(model, other ? original : repaired, 3)
    }
    if (other) s.open(helpers, library.replace('{ 0 }', '{ 2 }'), 1)
    const revision = (mode === 'cold' ? 2 : 4) + Number(other)
    const first = await inspect(s, revision, 'Success')
    if (mode === 'early') {
      assert(!s.jobs.some(j => j.kind === 'verify' && j.revision === 3), 'missed pre-diagnostic window')
    }
    assert.deepEqual(await inspect(s, revision, 'Success'), first)
    assert.equal(s.queries.at(-1).snapshotRequests, 0)
    console.log(JSON.stringify({mode, other, revision, label: first.contents.value}))
    return first
  }, [main])
}

for (const other of [false, true]) {
  const cold = await finalHover('cold', other)
  assert.match(cold.contents.value, /\bi32\b/)
  for (const mode of ['full', 'early', 'partial']) {
    test(`${mode} query then ${other ? 'restore dependency and edit sibling' : 'repair dependency'}`, async () => {
      assert.deepEqual(await finalHover(mode, other), cold)
    })
  }
}
