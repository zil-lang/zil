// node completion.mjs /path/to/zil-lsp [--fixtures]
// Fixture mode checks real diagnostics and the repaired binding, never completion success.
import assert from 'node:assert/strict'
import {test} from 'node:test'
import {withServer} from './lsp-client.mjs'

const [, , exe, mode] = process.argv
assert(exe && (!mode || mode === '--fixtures'))
const main = 'main.zil', model = 'model.zil'
const structs = [
  'pub struct Part { pub value: i32, pub fn read(self^) -> i32 { self.value } }',
  'pub struct Other { pub vacant: i32, pub fn reset(self^) -> i32 { self.vacant } }'
]
const cases = [
  ['local', ['fn other() -> i32 { let loopback = 3; loopback }'],
    'let local = 2; lo|', 'local', 6, ['loopback']],
  ['field', structs, 'let p = Part { value: 2 }; p.|', 'value', 5, ['vacant']],
  ['mid-token', structs, 'let p = Part { value: 2 }; p.va|x', 'value', 5, ['vacant']],
  ['method', structs, 'let p = Part { value: 2 }; p.re|()', 'read', 2, ['reset']],
  ['export', ['import model;'], 'model.re|()', 'read', 3, ['retired', 'restricted']]
]

for (const [name, preamble, use, label, kind, excluded] of cases) {
  test((mode ? 'fixture ' : 'completion ') + name, async () => {
    const files = {[main]: 'fn main() -> i32 { 0 }'}
    const target = name === 'export' ? model : main
    if (target === model) files[model] = 'pub fn retired() -> i32 { 0 }'
    await withServer(exe, files, async s => {
      const overlay = 'fn restricted() -> i32 { 0 }\r\npub fn read() -> i32 { 1 }'
      if (target === model) s.open(model, overlay)
      const line = preamble.length
      const body = 'fn main() -> i32 { /*中😀*/ ' + use + ' }'
      const text = [...preamble, body.replace('|', '')].join('\r\n')
      const position = {line, character: body.indexOf('|')}
      const dot = name === 'field'
      const start = {line, character: position.character - (dot ? 0 : 2)}
      const end = name === 'mid-token' ? {line, character: position.character + 1} : position
      const range = {start, end}
      const document = {uri: s.uri(main)}
      s.open(main, text)
      const revision = target === model ? 2 : 1
      const verify = rev => s.wait(() => s.jobs.find(j => j.kind === 'verify' && j.revision === rev))
      // A bare dot can stop at Parse, while a partial name reaches Verify.
      const rejected = await s.wait(() => s.jobs.find(j => j.revision === revision && j.status === 'SafeReject'))
      assert.equal(rejected.path, s.path(main))
      const context = dot ? {triggerKind: 2, triggerCharacter: '.'} : {triggerKind: 1}
      const args = {textDocument: document, position, context}
      const response = await s.request('textDocument/completion', args)
      let edit
      if (mode) {
        assert.equal(s.capabilities.completionProvider, undefined)
        assert.equal(response.error?.code, -32601)
        edit = {range, newText: label}
      } else {
        assert(!response.error, JSON.stringify(response.error))
        assert(s.capabilities.completionProvider)
        if (dot) assert(s.capabilities.completionProvider.triggerCharacters.includes('.'))
        const {items, isIncomplete} = response.result
        assert.equal(typeof isIncomplete, 'boolean')
        assert(items.every(i => typeof i.sortText === 'string' && i.sortText.length > 0))
        assert.deepEqual(items.map(i => i.sortText), items.map(i => i.sortText).sort())
        for (const other of excluded) assert(!items.some(i => i.label === other), other)
        const candidates = items.filter(i => i.label === label)
        assert.equal(candidates.length, 1)
        assert.equal(candidates[0].kind, kind)
        assert(candidates[0].detail?.length)
        edit = candidates[0].textEdit
        assert.deepEqual(edit, {range, newText: label})
        const repeat = await s.request('textDocument/completion', isIncomplete
          ? {...args, context: {triggerKind: 3}} : args)
        assert.deepEqual(repeat.result.items.find(i => i.label === label)?.textEdit, edit)
        await s.wait(() => s.queries.length >= 2)
        assert.equal(s.queries[1].snapshotRequests, 0)
        assert(s.queries.every(q => q.verificationRequests === 0 && q.revision === revision))
      }
      s.change(main, 2, [{range: edit.range, text: edit.newText}])
      assert.equal((await verify(revision + 1)).status, 'Success')
      const d = await s.request('textDocument/definition', {textDocument: document, position: start})
      assert.equal(d.result.uri, s.uri(target))
      const declaration = target === model ? overlay : text
      const row = name === 'local' ? line : target === model ? 1 : 0
      const character = declaration.split('\r\n')[row].indexOf(label)
      assert.deepEqual(d.result.range, {start: {line: row, character}, end: {line: row, character: character + label.length}})
    }, [main])
  })
}

if (!mode) test('cancel, edit and reopen a partial member with a reused request ID', async () => {
  const prefix = 'fn main() -> i32 { /*中😀*/ let p = Part { value: 2 }; p.'
  const text = [structs[0], prefix + ' }',
    ...Array.from({length: 192}, (_, i) => 'fn f' + i + '() -> i32 { 0 }')].join('\r\n')
  await withServer(exe, {[main]: 'fn main() -> i32 { 0 }'}, async s => {
    const pos = line => ({line, character: prefix.length})
    const query = line => s.startRequest('textDocument/completion', {
      textDocument: {uri: s.uri(main)}, position: pos(line),
      context: {triggerKind: 2, triggerCharacter: '.'}
    }, 'completion')
    s.open(main, text)
    const first = query(1)
    first.cancel()
    assert.equal((await first.reply).error?.code, -32800)
    const pending = query(1)
    s.change(main, 2, '\r\n' + text)
    assert.equal((await pending.reply).error?.code, -32801)
    const active = query(2)
    s.close(main)
    s.open(main, '\r\n\r\n' + text, 2)
    const old = await active.reply
    const edit = response => response.result.items.find(i => i.label === 'value').textEdit
    if (old.error) assert.equal(old.error.code, -32801)
    else assert.equal(edit(old).range.start.line, 2)
    assert.deepEqual(edit(await query(3).reply), {range: {start: pos(3), end: pos(3)}, newText: 'value'})
    assert(s.queries.every(q => q.verificationRequests === 0))
    await s.barrier()
  }, [main])
})
