// node crates/zil-ide/tests/interrupt.mjs /path/to/zil-lsp > interrupt.json
// Keep the 700-function workload and 102 ms pause from the original stdio audit.
import assert from 'node:assert/strict'
import {setTimeout as delay} from 'node:timers/promises'
import {withServer} from './lsp-client.mjs'

const file = 'main.zil', clean = 'fn main() -> i32 { 0 }'
const src = Array.from({length: 700}, (_, i) => `fn f${i}() -> i32 { ${i} }`).join('\n')
const samples = []
await withServer(process.argv[2], {[file]: clean}, async ({open, change, close, wait, jobs, published, barrier}) => {
  const job = (version, kind) => jobs.find(j => j.version === version && j.kind === kind)
  const verify = async version => {
    const v = await wait(() => job(version, 'verify'), 'verification v' + version)
    assert.equal(v.status, 'Success')
    assert.equal(v.verificationRuns, 1)
    assert.equal(v.verificationAttempts, 1)
  }
  open(file, clean)
  await verify(1)
  for (let i = 0; i < 20; i++) {
    const large = i * 2 + 2, small = large + 1
    change(file, large, src + `\nfn main() -> i32 { f${i}() }`)
    await wait(() => published.some(p => p.version === large && !p.diagnostics.length), 'clean v' + large)
    await delay(102)
    const sent = performance.now()
    change(file, small, 'fn main() -> i32 { let x = ; 0 }')
    const syntax = await wait(() => published.find(p => p.version === small &&
      p.diagnostics.some(d => d.code === 'E-PARSE-EXPRESSION')), 'syntax v' + small)
    const parse = await wait(() => job(small, 'parse'), 'parse v' + small)
    const v = job(large, 'verify')
    // Client latencies include transport. queueUs is the server's ready-to-worker interval.
    samples.push({large, small, syntaxMs: syntax.at - sent, parseQueueMs: parse.queueUs / 1000,
      cancelMs: v?.status === 'Cancelled' ? v.at - sent : null, verifyStatus: v?.status ?? 'not dispatched',
      verifyMs: v ? v.runUs / 1000 : null, verificationAttempts: v?.verificationAttempts ?? 0,
      verificationRuns: v?.verificationRuns ?? 0, tokenCancelled: v?.cancelled ?? false})
  }
  change(file, 42, clean)
  await verify(42)
  close(file)
  await barrier()
  const visible = published.filter(p => p.version != null)
  assert(visible.every((p, i) => !i || p.version >= visible[i - 1].version))
})

const cancelled = samples.filter(s => s.verifyStatus === 'Cancelled')
function stats(field) {
  const ms = samples.map(s => s[field]).filter(Number.isFinite).sort((a, b) => a - b)
  const q = p => ms[Math.ceil(p * ms.length) - 1] ?? null
  return {n: ms.length, p50: q(0.5), p95: q(0.95)}
}
const summary = {n: samples.length, cancelled: cancelled.length,
  cancelledAttempts: cancelled.reduce((n, s) => n + s.verificationAttempts, 0),
  cancelledRuns: cancelled.reduce((n, s) => n + s.verificationRuns, 0),
  cancelMs: stats('cancelMs'), parseQueueMs: stats('parseQueueMs'), syntaxMs: stats('syntaxMs')}
console.log(JSON.stringify({summary, samples}, null, 2))
assert(cancelled.length, 'no old verify was interrupted')
