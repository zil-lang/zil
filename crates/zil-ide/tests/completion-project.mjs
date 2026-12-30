// node completion-project.mjs /path/to/zil-lsp [--fixtures]
// The control applies the expected edit manually. Only the default mode tests candidates.
import assert from 'node:assert/strict'
import {test} from 'node:test'
import {withServer} from './lsp-client.mjs'

const [, , exe, mode] = process.argv
assert(exe && (!mode || mode === '--fixtures'))
const main = 'main.zil', model = 'model.zil'
const original = 'fn main() -> i32 { 0 }'
const point = (line, character) => ({line, character})
const range = (start, length) => ({start, end: point(start.line, start.character + length)})
const verify = (s, revision) => s.wait(() => s.jobs.find(j =>
  j.kind === 'verify' && j.path === s.path(main) && j.revision === revision), 'Verify ' + revision)
const part = [
  'pub struct Part { pub value: i32, secret: i32,',
  '    pub fn measure(self^) -> i32 { self.value }',
  '    fn memo(self^) -> i32 { self.secret }',
  '}',
  'pub fn make() -> Part { Part { value: 2, secret: 3 } }'
].join('\r\n')
const boxed = 'pub struct Cell<T> { pub value: T, }'
const make = 'pub struct Part { pub value: i32, }\r\nfn make() -> Part { Part { value: 3 } }'
const cases = [
  ['shadow', '', 'let local = true; if local { let local = 4; loca| } else { 0 }',
    'loca', 'local', 6, 'i32', [], null, 'let local = 4'],
  ['field visibility', 'import model;', 'let p = model.make(); p.|',
    '', 'value', 5, 'i32', ['secret', 'memo'], part, 'value: i32'],
  ['method visibility', 'import model;', 'let p = model.make(); p.me|()',
    'me', 'measure', 2, 'i32', ['memo'], part, 'measure(self'],
  ['generic number', boxed, 'let p = Cell { value: 3 }; p.va|',
    'va', 'value', 5, 'i32', [], null, 'value: T'],
  ['generic bool', boxed, 'let p = Cell { value: true }; p.va|',
    'va', 'value', 5, 'bool', [], null, 'value: T'],
  ['call result', make, 'make().|', '', 'value', 5, 'i32', [], null, 'value: i32']
]

async function choose(s, position, prefix, label, kind, type, forbidden) {
  const start = point(position.line, position.character - prefix.length)
  const expected = {range: {start, end: position}, newText: label}
  const context = prefix ? {triggerKind: 1} : {triggerKind: 2, triggerCharacter: '.'}
  const response = await s.request('textDocument/completion', {textDocument: {uri: s.uri(main)}, position, context})
  if (mode) {
    assert.equal(s.capabilities.completionProvider, undefined)
    assert.equal(response.error?.code, -32601)
    return expected
  }
  assert(!response.error, JSON.stringify(response.error))
  const {items} = response.result
  for (const other of forbidden) assert(!items.some(i => i.label === other), 'unexpected ' + other)
  const selected = items.filter(i => i.label === label)
  assert.equal(selected.length, 1, JSON.stringify(items))
  assert.equal(selected[0].kind, kind)
  assert.match(selected[0].detail, new RegExp('\\b' + type + '\\b'))
  assert.deepEqual(selected[0].textEdit, expected)
  return selected[0].textEdit
}

async function repair(s, version, revision, edit, target, expected, type) {
  s.change(main, version, [{range: edit.range, text: edit.newText}])
  assert.equal((await verify(s, revision)).status, 'Success')
  const args = {textDocument: {uri: s.uri(main)}, position: edit.range.start}
  const location = await s.request('textDocument/definition', args)
  assert.deepEqual(location.result, {uri: s.uri(target), range: range(expected, edit.newText.length)})
  const hover = await s.request('textDocument/hover', args)
  assert.match(hover.result.contents.value, new RegExp('\\b' + type + '\\b'))
  assert(s.queries.every(q => !q.verificationRequests))
}

for (const [name, decl, use, prefix, label, kind, type, hidden, overlay, marker] of cases) {
  test((mode ? 'control ' : 'completion ') + name, async () => {
    const files = {[main]: original}
    if (overlay) files[model] = 'pub fn obsolete() -> i32 { 0 }'
    await withServer(exe, files, async s => {
      const line = 'fn probe() -> ' + type + ' { /*雪😀*/ ' + use + ' }'
      const source = decl + '\r\n' + line.replace('|', '')
      const position = point(decl.split('\r\n').length, line.indexOf('|'))
      if (overlay) s.open(model, overlay)
      s.open(main, source)
      const revision = overlay ? 2 : 1
      await s.wait(() => s.jobs.find(j => j.path === s.path(main) && j.revision === revision && j.status === 'SafeReject'))
      const edit = await choose(s, position, prefix, label, kind, type, hidden)
      const lines = (overlay ?? source).split('\r\n')
      const row = lines.findIndex(l => l.includes(marker))
      const expected = point(row, lines[row].indexOf(marker) + marker.indexOf(label))
      await repair(s, 2, revision + 1, edit, overlay ? model : main, expected, type)
      if (hidden.length) {
        const denied = hidden[0]
        s.change(main, 3, [{range: range(edit.range.start, label.length), text: denied}])
        assert.equal((await verify(s, revision + 2)).status, 'SafeReject')
        await s.wait(() => s.published.some(p => p.version === 3 && p.file === main
          && p.diagnostics.some(d => d.code === 'E-VISIBILITY')), 'private member diagnostic')
      }
    }, [main])
  })
}

test((mode ? 'control ' : 'completion ') + 'module exports follow unsaved edits and reopen', async () => {
  const moduleText = name => 'fn hidden() -> i32 { 3 }\r\npub fn ' + name + '() -> i32 { 2 }'
  const names = ['diskValue', 'draftValue', 'editedValue', 'reopenedValue']
  const prefix = 'fn main() -> i32 { /*中😀*/ model.'
  const source = 'import model;\r\n' + prefix + '() }'
  await withServer(exe, {[main]: original, [model]: moduleText(names[0])}, async s => {
    s.open(main, source)
    // Leave the entry and cursor untouched across all dependency revisions.
    const select = label => choose(s, point(1, prefix.length), '', label, 3, 'i32',
      ['hidden', ...names.filter(n => n !== label)])
    await select(names[0])
    s.open(model, moduleText(names[1]), 1)
    await select(names[1])
    s.change(model, 2, moduleText(names[2]))
    await select(names[2])
    s.close(model)
    await select(names[0])
    s.open(model, moduleText(names[3]), 1)
    const edit = await select(names[3])
    await repair(s, 2, 6, edit, model, point(1, 7), 'i32')
    s.change(main, 3, [{range: range(edit.range.start, names[3].length), text: 'hidden'}])
    assert.equal((await verify(s, 7)).status, 'SafeReject')
    await s.wait(() => s.published.some(p => p.version === 3 && p.file === main
      && p.diagnostics.some(d => d.code === 'E-VISIBILITY'
        && (d.relatedInformation || []).some(r => r.location?.uri === s.uri(model)))), 'non-exported function')
    s.change(model, 2, 'pub ' + moduleText(names[3]))
    assert.equal((await verify(s, 8)).status, 'Success')
  }, [main])
})

if (!mode) test('tuple slots require only one participating entry', async () => {
  const mainText = 'import model; fn main() -> i32 { model.read() }'
  const prefix = 'pub fn read() -> i32 { let p = (4, true); /*雪😀*/ p.'
  const position = point(0, prefix.length)
  const other = 'other.zil'
  await withServer(exe, {[main]: mainText, [other]: original, [model]: original}, async s => {
    s.open(model, prefix + ' }')
    const ask = async () => {
      const response = await s.request('textDocument/completion', {
        textDocument: {uri: s.uri(model)}, position, context: {triggerKind: 2, triggerCharacter: '.'}
      })
      assert(!response.error, JSON.stringify(response.error))
      return response.result
    }
    const slots = await ask()
    assert.deepEqual(slots.items.map(i => [i.label, i.kind, i.detail]), [['0', 5, 'i32'], ['1', 5, 'bool']])
    for (const item of slots.items) {
      assert.deepEqual(item.textEdit, {range: {start: position, end: position}, newText: item.label})
    }
    s.open(other, mainText)
    assert.equal(await ask(), null)
    s.close(other)
    assert.deepEqual(await ask(), slots)
  }, [main, other])
})

if (!mode) test('completion and hover share each entry snapshot across requests', async () => {
  const other = 'other.zil'
  const entry = 'import model; fn main() -> i32 { model.read() }'
  const prefix = 'pub fn read() -> i32 { let local = 7; /*😀*/ loc'
  await withServer(exe, {[main]: entry, [other]: 'import extra; ' + entry,
    'extra.zil': 'pub fn zero() -> i32 { 0 }', [model]: original}, async s => {
    s.open(model, prefix + 'al }')
    const cursor = {textDocument: {uri: s.uri(model)}, position: point(0, prefix.length)}
    const complete = () => s.request('textDocument/completion', cursor)
    const hover = () => s.request('textDocument/hover', cursor)
    const result = (await complete()).result
    const local = result.items.find(i => i.label === 'local')
    const edit = {range: range(point(0, prefix.length - 3), 5), newText: 'local'}
    assert.deepEqual(local.textEdit, edit)
    assert.match((await hover()).result.contents.value, /i32/)
    assert.deepEqual((await complete()).result, result)
    s.change(model, 2, prefix.replace('7', '8') + 'al }')
    assert.match((await hover()).result.contents.value, /i32/)
    assert.deepEqual((await complete()).result, result)
    await s.wait(() => s.queries.length >= 5, 'shared query traces')
    assert.deepEqual(s.queries.map(q => q.snapshotRequests), [2, 0, 0, 2, 0])
    assert(s.queries.every(q => q.verificationRequests === 0))
    console.log(JSON.stringify(s.queries.map(q => [q.revision, q.query, q.snapshotRequests])))
  }, [main, other])
})
