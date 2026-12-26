// node safety.mjs /path/to/zil-lsp — requires project inputs and structured safety diagnostics.
import assert from 'node:assert/strict'
import {test} from 'node:test'
import {withServer} from './lsp-client.mjs'

const exe = process.argv[2]
const main = 'main.zil', model = 'model.zil'
const entry = 'import model;\npub fn main() -> i32 { return model.fetch(); }\n'
const clean = 'pub fn fetch() -> i32 { 7 }\n'
const broken = `fn consume<T>(v: T) { _ = v; }
pub fn fetch() -> i32 {
    var x: i32 = 1;
    let r: i32^ = /*中😀*/ x^;
    let m: i32~ = /*中😀*/ x~;
    m.* = 2;
    let a: i32 = r.*;
    var z: i32 = 10;
    let pz: i32~ = z~;
    consume(pz);
    pz.* = 20;
    return a + z;
}
`

async function verify(s, revision, status) {
  const job = await s.wait(() => s.jobs.find(j => j.kind === 'verify' && j.revision === revision), 'Verify')
  await s.barrier()
  assert.equal(job.status, status)
  return job
}

test('unsaved loan and move errors retain separate evidence until each is repaired', async () => {
  await withServer(exe, {[main]: entry, [model]: clean}, async s => {
    const check = async (version, text, expected) => {
      if (version === 1) s.open(model, text)
      else s.change(model, version, text)
      const job = await verify(s, version + 1, expected.length ? 'SafeReject' : 'Success')
      assert.equal(job.outcome, 'Complete')
      const p = s.published.findLast(p => p.file === model)
      assert.equal(p.version, version)
      assert.equal(p.diagnostics.length, expected.length)
      const range = (line, token) => {
        const character = text.split('\n')[line].indexOf(token)
        assert(character >= 0)
        return {start: {line, character}, end: {line, character: character + token.length}}
      }
      for (const [i, [rule, line, token, related]] of expected.entries()) {
        const d = p.diagnostics[i]
        assert.equal(d.code, 'E-SAFETY-SOLVE')
        assert.equal(d.severity, 1)
        assert.deepEqual(d.range, range(line, token))
        assert(d.data.notes.includes('rule: ' + rule))
        assert(d.message.includes(d.data.message))
        assert.deepEqual(d.data.related.map(r => r.role), related.map(([role]) => role))
        assert.deepEqual(d.relatedInformation.map(r => r.location), related.map(([, line, token]) =>
          ({uri: s.uri(model), range: range(line, token)})))
      }
      s.checkDisk()
    }
    const loan = ['borrow-conflict', 4, 'x~', [['borrow_created', 3, 'x^'], ['later_use', 6, 'r.*']]]
    const move = ['use-after-move', 10, 'pz.* = 20;', [['conflicting_access', 9, 'consume(pz)']]]
    s.open(main, entry)
    await check(1, broken, [loan, move])
    await check(2, broken.replace('    let m: i32~ = /*中😀*/ x~;\n    m.* = 2;', '\n'), [move])
    await check(3, clean, [])
    assert(s.published.every(p => p.file === model || !p.diagnostics.length))
    assert(!s.logs.some(m => m.includes('E-SAFETY-SOLVE')))
  }, [main])
})

test('invalid UTF-8 is reported without inventing a source range', async () => {
  await withServer(exe, {[main]: entry, [model]: Buffer.from([0xff, 0x80])}, async s => {
    s.open(main, entry)
    const failed = await verify(s, 1, 'SafeReject')
    assert.equal(failed.outcome, 'Partial')
    assert(s.logs.some(m => m.includes('E-UTF8 (no confirmed source range)')))
    s.open(model, clean)
    assert.equal((await verify(s, 2, 'Success')).outcome, 'Complete')
    assert(s.published.every(p => !p.diagnostics.length))
  }, [main])
})
