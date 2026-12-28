// Real stdio client. Only initial fixtures are written to the private directory.
import assert from 'node:assert/strict'
import {spawn} from 'node:child_process'
import {mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, writeFileSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {join, relative, resolve} from 'node:path'
import {setTimeout as delay} from 'node:timers/promises'
import {fileURLToPath, pathToFileURL} from 'node:url'

export async function withServer(exe, initialFiles, run, entries = []) {
  // Expand Windows short names in TEMP just as the compiler does for source paths.
  const root = realpathSync.native(mkdtempSync(join(tmpdir(), 'zil 中文😀 # %-')))
  const path = file => join(root, file)
  const uri = file => pathToFileURL(path(file)).href
  const checkDisk = (files = initialFiles) => {
    assert.deepEqual(readdirSync(root).sort(), Object.keys(files).sort())
    for (const [file, text] of Object.entries(files))
      assert.deepEqual(readFileSync(path(file)), Buffer.from(text), file)
  }
  const jobs = [], queries = [], published = [], logs = [], proofStatuses = [], proves = [], replies = new Map()
  let id = 0, stderr = '', buffer = Buffer.alloc(0), child, closed, failure
  const guard = f => data => {
    try { f(data) } catch (e) { failure ??= e }
  }
  const send = message => {
    const body = Buffer.from(JSON.stringify({jsonrpc: '2.0', ...message}))
    child.stdin.write(Buffer.concat([Buffer.from('Content-Length: ' + body.length + '\r\n\r\n'), body]))
  }
  const wait = async (test, label = 'response') => {
    const until = performance.now() + 5000
    for (;;) {
      if (failure) throw failure
      const value = test()
      if (value) return value
      if (child.exitCode !== null || child.signalCode || performance.now() > until)
        throw Error('Missing ' + label + ' ' + JSON.stringify({last: jobs.at(-1), log: logs.at(-1)}))
      await delay(2)
    }
  }
  const startRequest = (method, params = null, key = ++id) => {
    replies.delete(key)
    send({id: key, method, params})
    return {reply: wait(() => replies.get(key), method),
      cancel: () => send({method: '$/cancelRequest', params: {id: key}})}
  }
  const request = (method, params) => startRequest(method, params).reply
  const barrier = async () => assert.equal((await request('test/barrier')).error.code, -32601)
  const open = (file, text, version = 1) => send({method: 'textDocument/didOpen',
    params: {textDocument: {uri: uri(file), languageId: 'zil', version, text}}})
  const change = (file, version, edits) => send({method: 'textDocument/didChange',
    params: {textDocument: {uri: uri(file), version}, contentChanges: typeof edits === 'string' ? [{text: edits}] : edits}})
  const close = file => send({method: 'textDocument/didClose', params: {textDocument: {uri: uri(file)}}})
  const save = file => send({method: 'textDocument/didSave', params: {textDocument: {uri: uri(file)}}})
  const watched = (file, type) => send({method: 'workspace/didChangeWatchedFiles', params: {changes: [{uri: uri(file), type}]}})
  try {
    for (const [file, text] of Object.entries(initialFiles)) writeFileSync(path(file), text, {flag: 'wx'})
    child = spawn(resolve(exe), [], {cwd: root, env: {...process.env, ZIL_LSP_TRACE: '1'}})
    closed = new Promise(resolve => child.once('close', (code, signal) => resolve([code, signal])))
    child.on('error', err => { failure ??= err })
    child.stdin.on('error', err => { failure ??= err })
    child.stderr.setEncoding('utf8').on('data', guard(chunk => {
      const lines = (stderr + chunk).split('\n')
      stderr = lines.pop()
      for (const line of lines) {
        const event = JSON.parse(line)
        if (event.query) queries.push(event)
        if (event.event === 'prove') proves.push({...event, at: performance.now()})
        if (event.kind) jobs.push({...event, at: performance.now()})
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
        if (msg.method === 'textDocument/publishDiagnostics') {
          const file = relative(root, fileURLToPath(msg.params.uri))
          assert.equal(msg.params.uri, uri(file))
          published.push({...msg.params, file, at: performance.now()})
        } else if (msg.method === 'window/logMessage') logs.push(msg.params.message)
        else if (msg.method === 'zil/proofStatus') proofStatuses.push({...msg.params, at: performance.now()})
        else if (msg.id !== undefined) {
          assert(!replies.has(msg.id), 'duplicate response for ' + msg.id)
          replies.set(msg.id, msg)
        }
      }
    }))
    const init = await request('initialize', {rootUri: uri(''), workspaceFolders: [{uri: uri(''), name: 'probe'}],
      capabilities: {textDocument: {publishDiagnostics: {versionSupport: true, relatedInformation: true, dataSupport: true}}},
      initializationOptions: entries.length ? {zil: {entries: entries.map(uri)}} : undefined})
    assert.equal(init.result.capabilities.positionEncoding ?? 'utf-16', 'utf-16')
    assert.equal(init.result.capabilities.textDocumentSync.change, 2)
    send({method: 'initialized', params: {}})
    const result = await run({open, change, close, save, watched, jobs, queries, published, logs, proofStatuses, proves,
      wait, barrier, uri, path, checkDisk, request, startRequest, capabilities: init.result.capabilities})
    assert.equal((await request('shutdown')).result, null)
    send({method: 'exit', params: null})
    assert.deepEqual(await Promise.race([closed, delay(3000, null, {ref: false})]), [0, null])
    if (failure) throw failure
    assert.equal(buffer.length, 0)
    assert.equal(stderr, '')
    assert(jobs.length && jobs.every(j => j.proverCalls === 0 && j.externalSolvers === 0))
    checkDisk()
    return result
  } finally {
    if (child && child.exitCode === null && !child.signalCode) child.kill('SIGKILL')
    if (closed) await closed
    rmSync(root, {recursive: true, force: true})
  }
}
