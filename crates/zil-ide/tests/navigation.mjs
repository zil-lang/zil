// node navigation.mjs /path/to/zil-lsp [--baseline]
import assert from 'node:assert/strict'
import {withServer} from './lsp-client.mjs'

const [, , exe, mode] = process.argv
assert(exe && (!mode || mode === '--baseline'))
const main = 'main.zil', dep = 'model.zil'
const text = 'import model;\r\nfn main() -> i32 { /*中😀*/ model.read() }'
const disk = '/*雪😀*/ pub fn read() -> i32 { 1 }'
const overlay = '// 未保存\r\n/*中文😀*/ pub fn read() -> i32 { 2 }'
const point = (line, character) => ({line, character})
const name = (source, line) => {
  const col = source.split('\n')[line].indexOf('read')
  return {start: point(line, col), end: point(line, col + 4)}
}
const observations = []
await withServer(exe, {[main]: text, [dep]: disk}, async s => {
  const params = {textDocument: {uri: s.uri(main)}, position: name(text, 1).start}
  const definition = 'textDocument/definition', hover = 'textDocument/hover'
  const ready = revision => s.wait(() => s.jobs.find(j => j.kind === 'verify'
    && j.revision === revision && j.status === 'Success'), 'verified revision ' + revision)
  s.open(main, text, 1)
  await ready(1)
  if (mode === '--baseline') {
    assert(!s.capabilities.definitionProvider && !s.capabilities.hoverProvider)
    for (const method of [definition, hover]) {
      const reply = await s.request(method, params)
      assert.equal(reply.error?.code, -32601)
      observations.push({method, code: reply.error.code})
    }
    return
  }
  assert(s.capabilities.definitionProvider && s.capabilities.hoverProvider)
  async function inspect(source, line) {
    const runs = s.jobs.length
    const r = await s.request(definition, params)
    const all = Array.isArray(r.result) ? r.result : [r.result]
    assert.equal(all.length, 1)
    const target = all[0]
    assert.equal(target.uri ?? target.targetUri, s.uri(dep))
    assert.deepEqual(target.range ?? target.targetSelectionRange, name(source, line))
    const h = await s.request(hover, params)
    assert.match(JSON.stringify(h.result.contents), /\bi32\b/)
    assert.deepEqual(h.result.range, name(text, 1))
    await s.barrier()
    assert(!s.jobs.slice(runs).some(j => j.kind === 'verify'))
    observations.push({definition: target, hover: h.result})
  }
  await inspect(disk, 0)
  s.open(dep, overlay, 7)
  await ready(2)
  await inspect(overlay, 1)
  const old = s.startRequest(hover, params)
  old.cancel()
  const response = await old.reply
  if (response.error) assert.equal(response.error.code, -32800)
  else assert.deepEqual(response.result, observations.at(-1).hover)
  s.close(dep)
  await ready(3)
  await inspect(disk, 0)
  s.open(dep, '\r\n' + overlay, 7)
  await ready(4)
  await inspect('\r\n' + overlay, 2)
}, [main])
console.log(JSON.stringify({scope: mode ? 'unadvertised baseline' : 'compiler queries', observations}, null, 2))
