import assert from 'node:assert/strict'
import { test } from 'node:test'
import { changedFields, patchOf, rebase, resolve, saved, startEdit } from '../src/lib/draft.ts'

const server = (change = {}) => ({
  kind: 'feature', priority: 'normal', title: 'Export', text: 'As CSV', criteria: [''], repos: ['api'], labels: ['a'],
  runAnalysis: true, runPlanning: false, ...change,
}) as Parameters<typeof startEdit>[0]

test('only changed fields are sent, others follow the server', () => {
  const e = startEdit(server())
  e.draft.title = 'Export orders '
  // meanwhile: moved to Planning elsewhere, which turns planning on
  const now = server({ runPlanning: true, labels: ['a', 'b'] })
  assert.deepEqual(rebase(e, now), [])
  assert.deepEqual(patchOf(e, []), { title: 'Export orders' })
  assert.equal(e.draft.runPlanning, true)
  assert.deepEqual(e.draft.labels, ['a', 'b'])
})

test('a whole request is sent with the latest values of its untouched parts', () => {
  const e = startEdit(server())
  e.draft.criteria = ['UTF-8', ' ']
  rebase(e, server({ text: 'As XML' }))
  assert.deepEqual(patchOf(e, []), { requirement: { text: 'As XML', criteria: ['UTF-8'], repos: ['api'] } })
})

test('the same field changed on both sides is a conflict until it is resolved', () => {
  const e = startEdit(server())
  e.draft.title = 'Mine'
  const now = server({ title: 'Theirs' })
  assert.deepEqual(rebase(e, now), ['title'])
  assert.deepEqual(rebase(e, now), ['title'], 'asking again does not hide it')
  const other = structuredClone(e)
  resolve(e, now, 'title', true)
  assert.deepEqual([rebase(e, now), patchOf(e, [])], [[], { title: 'Mine' }])
  resolve(other, now, 'title', false)
  assert.deepEqual([rebase(other, now), patchOf(other, []), other.draft.title], [[], null, 'Theirs'])
  // the same change on both sides is none
  const same = startEdit(server())
  same.draft.title = 'Theirs'
  assert.deepEqual([rebase(same, now), changedFields(same)], [[], []])
})

test('a field that can no longer change stays a visible change and does not block the rest', () => {
  const e = startEdit(server())
  e.draft.text = 'As PDF'
  e.draft.priority = 'high'
  assert.deepEqual(patchOf(e, ['text', 'criteria', 'repos']), { priority: 'high' })
  saved(e, structuredClone(e.draft), server({ priority: 'high' }), ['text', 'criteria', 'repos'])
  assert.deepEqual(changedFields(e), ['text'])
})

test('what is typed while a save runs is kept', () => {
  const e = startEdit(server())
  e.draft.title = 'One'
  const sent = structuredClone(e.draft)
  e.draft.title = 'One two'
  e.draft.text = 'More'
  saved(e, sent, server({ title: 'One' }), [])
  assert.deepEqual(patchOf(e, []), { title: 'One two', requirement: { text: 'More', criteria: [], repos: ['api'] } })
})
