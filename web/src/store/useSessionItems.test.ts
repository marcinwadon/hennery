import { act, renderHook, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { SessionCatalog } from '../generated/protocol'
import type { EntryPage, Item, ItemPage } from '../generated/view'
import { json, liveStream, routed, type Call, type LiveStream } from '../test-stream'
import { ASIDE_MAX } from './items'
import { SessionItemsController, useSessionItems } from './useSessionItems'
import { deferred } from '../test-locks'

// A session id that needs encoding in a path.
const ID = 's/1 x'
const PAGE_PATH = '/api/view/sessions/s%2F1%20x'
const STREAM_PATH = '/api/stream/view/sessions/s%2F1%20x'
const CATALOG_PATH = '/api/sessions/s%2F1%20x/catalog'

function message(id: string, turn: string | undefined, version = 1, ts = '2026-10-02T10:00:00.000Z', first_event_id = version): Item {
  return { id, version, first_event_id, ts, ...(turn === undefined ? {} : { turn_id: turn }), kind: 'message', text: id } as Item
}

function page(items: Item[], revision: number, older = false): ItemPage {
  return { items, older, epoch: 'e1', revision }
}

function catalog(model: string): SessionCatalog {
  return { session_id: ID, config_options: [], commands: [], model }
}

const FAST = { retryMs: () => 5, resyncedMs: 400 }

/** A server for one session: pages served in turn (the last repeats), a
 *  catalogue, and a new live stream per connection. Pages by entries
 *  (`?entries=`) go to `options.entries`; with none, the index is
 *  unavailable (503), and the session is read by turns, as these pages are. */
function server(pages: (ItemPage | number)[], options: { older?: Record<string, ItemPage | number>; entries?: (url: URL) => Response | Promise<Response> } = {}) {
  const streams: LiveStream[] = []
  const catalogs: SessionCatalog[] = [catalog('m1')]
  const answer = (value: ItemPage | number) => (typeof value === 'number' ? json({ code: 'x', message: 'x' }, value) : json(value))
  const t = routed((call: Call) => {
    const url = new URL(call.path, 'http://h')
    if (url.pathname === PAGE_PATH) {
      if (url.searchParams.has('entries')) return options.entries?.(url) ?? json({ code: 'index_unavailable', message: 'no index' }, 503)
      const before = url.searchParams.get('before_turn')
      if (before !== null) return answer(options.older?.[before] ?? 500)
      return answer(pages.length > 1 ? pages.shift()! : pages[0])
    }
    if (url.pathname === CATALOG_PATH) return json(catalogs.length > 1 ? catalogs.shift()! : catalogs[0])
    if (url.pathname === STREAM_PATH) {
      const live = liveStream()
      streams.push(live)
      return live.response
    }
    return json({ code: 'not_found', message: 'no' }, 404)
  })
  /** The calls to `path`, the pages by entries left out (`entriesOf`). */
  const of = (path: string) => t.calls.filter((c) => { const u = new URL(c.path, 'http://h'); return u.pathname === path && !u.searchParams.has('entries') })
  const entriesOf = () => t.calls.filter((c) => { const u = new URL(c.path, 'http://h'); return u.pathname === PAGE_PATH && u.searchParams.has('entries') }).map(c => new URL(c.path, 'http://h'))
  return { ...t, streams, catalogs, of, entriesOf }
}

afterEach(() => {
  // @ts-expect-error clear the stub between tests
  delete window.matchMedia
})

describe('useSessionItems', () => {
  it.each(['permission', 'elicitation'] as const)('recovers a pending %s after a silent gap by replay or resync', async kind => {
    vi.useFakeTimers()
    const question: Item = {
      id: 'question:p', version: 12, first_event_id: 12, ts: '2026-10-02T10:00:01.000Z', turn_id: 't1',
      kind: 'question', pending_id: 'p', question_kind: kind,
      request: kind === 'permission'
        ? { type: 'permission', title: 'Write notes', options: [{ option_id: 'yes', name: 'Allow', option_kind: 'allow_once' }] }
        : { type: 'elicitation', message: 'Choose a name', fields: [], form_supported: true },
      answerable: true, state: 'open', answered: false,
    }
    try {
      for (const recovery of ['replay', 'resync']) {
        const s = server([page([message('a', 't1')], 10), page([question], 12)])
        const controller = new SessionItemsController(s.client, ID, () => undefined)
        controller.start()
        try {
          await vi.advanceTimersByTimeAsync(0)
          s.streams[0].event('item', message('a', 't1', 11), 'e1:11')
          await vi.advanceTimersByTimeAsync(0)
          await vi.advanceTimersByTimeAsync(45_000)
          expect(controller.getSnapshot().stream).toBe('reconnecting')
          expect(s.streams[0].cancelled).toBe(true)
          await vi.advanceTimersByTimeAsync(1000)
          expect(s.of(STREAM_PATH).map(c => c.headers['Last-Event-ID'])).toEqual(['e1:10', 'e1:11'])
          // This question was created during the lost connection.
          if (recovery === 'replay') s.streams[1].event('item', question, 'e1:12')
          else s.streams[1].send('event: resync_required\n\n')
          await vi.advanceTimersByTimeAsync(0)
          expect(controller.getSnapshot().store.items.find(i => i.id === question.id)).toEqual(question)
          expect(s.of(PAGE_PATH)).toHaveLength(recovery === 'replay' ? 1 : 2)
          if (recovery === 'resync') {
            expect(s.streams[1].cancelled).toBe(true)
            expect(s.of(STREAM_PATH)[2].headers['Last-Event-ID']).toBe('e1:12')
          }
        } finally { controller.stop() }
      }
      expect(vi.getTimerCount()).toBe(0)
    } finally { vi.useRealTimers() }
  })

  it.each(['http-first', 'sse-first', 'removed'])('fences a bounded old-card read against the stream: %s', async order => {
    const response = deferred<Response>()
    const stream = liveStream()
    const q = (version: number) => ({ id: 'question:p', kind: 'question', pending_id: 'p', version, first_event_id: 5, turn_id: 'old', ts: '2020-01-01T00:00:00Z' } as Item)
    const t = routed(call => {
      if (call.path.includes('/questions/')) return response.promise
      if (call.path === STREAM_PATH) return stream.response
      if (call.path === CATALOG_PATH) return json(catalog('m'))
      return json(page([message('tail', 'new', 1, '2026-10-02T10:00:00.000Z', 100)], 10, true))
    })
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: t.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    let reading!: Promise<void>
    act(() => { reading = result.current.loadQuestion('p') })
    if (order !== 'http-first') {
      act(() => stream.event(order === 'removed' ? 'session_removed' : 'item', q(12)))
      await waitFor(() => expect(order === 'removed' ? result.current.removed : result.current.pinned[0]?.version).toBe(order === 'removed' ? true : 12))
    }
    await act(async () => { response.resolve(json(q(order === 'http-first' ? 14 : 11))); await reading })
    if (order === 'removed') { expect(result.current.pinned).toEqual([]); return }
    act(() => stream.event('item', q(order === 'http-first' ? 13 : 12)))
    await act(async () => {})
    expect(result.current.pinned).toHaveLength(1)
    expect(result.current.pinned[0].version).toBe(order === 'http-first' ? 14 : 12)
    expect(t.calls.filter(c => c.path === STREAM_PATH)).toHaveLength(1)
  })
  it('opens: the first page, the catalogue, then the stream from the page’s anchor', async () => {
    const s = server([page([message('a', 't1')], 10)])
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    expect(result.current.loading).toBe(true)
    await waitFor(() => expect(result.current.stream).toBe('open'))
    expect(result.current.items.map((i) => i.id)).toEqual(['a'])
    expect(result.current.loading).toBe(false)
    expect(result.current.catalog?.model).toBe('m1')
    expect(s.of(PAGE_PATH)[0].path).toBe(PAGE_PATH)
    expect(s.of(STREAM_PATH)).toHaveLength(1)
    expect(s.of(STREAM_PATH)[0].headers['Last-Event-ID']).toBe('e1:10')
    expect(s.of(STREAM_PATH)[0].path).toBe(STREAM_PATH)
  })

  it('asks for 8 groups under 768 px', async () => {
    window.matchMedia = vi.fn().mockImplementation((query: string) => ({
      matches: query === '(max-width: 767px)',
      addEventListener: () => {},
      removeEventListener: () => {},
    })) as unknown as typeof window.matchMedia
    const s = server([page([message('a', 't1')], 10)])
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    expect(s.of(PAGE_PATH)[0].path).toBe(`${PAGE_PATH}?limit=8`)
  })

  it('applies upserts and removals from the stream', async () => {
    const s = server([page([message('a', 't1', 1)], 10)])
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(s.streams).toHaveLength(1))
    act(() => {
      s.streams[0].event('item', { ...message('a', 't1', 2), text: 'changed' })
      s.streams[0].event('item', message('b', 't1', 3), 'e1:12')
    })
    await waitFor(() => expect(result.current.items.map((i) => i.id)).toEqual(['a', 'b']))
    expect((result.current.items[0] as Item & { text: string }).text).toBe('changed')
    act(() => s.streams[0].event('item_removed', { id: 'a' }, 'e1:13'))
    await waitFor(() => expect(result.current.items.map((i) => i.id)).toEqual(['b']))
  })

  it('says reconnecting while the stream is lost', async () => {
    const s = server([page([], 10)])
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    act(() => {
      s.streams[0].event('item', message('a', 't1'), 'e1:11')
      s.streams[0].end()
    })
    await waitFor(() => expect(result.current.stream).toBe('reconnecting'))
    await waitFor(() => expect(s.streams).toHaveLength(2), { timeout: 3000 })
    expect(s.of(STREAM_PATH)[1].headers['Last-Event-ID']).toBe('e1:11')
    await waitFor(() => expect(result.current.stream).toBe('open'))
    // No page was fetched again.
    expect(s.of(PAGE_PATH)).toHaveLength(1)
  })

  it('on resync_required: closes at once, refetches, replaces the store and reopens from the new anchor', async () => {
    const s = server([page([message('c', 't3')], 10, true), page([message('x', 't9')], 20, true)], {
      older: { t3: page([message('a', 't1')], 10, false) },
    })
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    expect(result.current.loads).toBe(1)
    await act(() => result.current.loadOlder())
    expect(s.of(PAGE_PATH)[1].path).toBe(`${PAGE_PATH}?before_turn=t3`)
    expect(result.current.items.map((i) => i.id)).toEqual(['a', 'c'])
    // An older page is not a first page.
    expect(result.current.loads).toBe(1)
    act(() => s.streams[0].send('event: resync_required\ndata: {}\n\n'))
    await waitFor(() => expect(result.current.items.map((i) => i.id)).toEqual(['x']))
    // The items were replaced: the view's window goes back to the tail.
    expect(result.current.loads).toBe(2)
    expect(result.current.older).toBe(true)
    expect(result.current.resynced).toBe(true)
    await waitFor(() => expect(result.current.stream).toBe('open'))
    // The old stream was closed, never reconnected with the old anchor.
    expect(s.streams[0].cancelled).toBe(true)
    expect(s.of(STREAM_PATH).map((c) => c.headers['Last-Event-ID'])).toEqual(['e1:10', 'e1:20'])
    // The catalogue too: a gap may have hidden a change of it.
    expect(s.of(CATALOG_PATH)).toHaveLength(2)
    await waitFor(() => expect(result.current.resynced).toBe(false))
  })

  it.each([
    ['item', 'not json'],
    ['item', '{"id":"a"}'],
    ['item_removed', '{"nope":1}'],
    ['catalog_changed', '{"model":"x"}'],
  ])('a malformed %s message (%s) resyncs', async (event, data) => {
    const s = server([page([message('a', 't1')], 10), page([message('y', 't2')], 30)])
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    act(() => s.streams[0].send(`event: ${event}\ndata: ${data}\nid: e1:15\n\n`))
    await waitFor(() => expect(result.current.items.map((i) => i.id)).toEqual(['y']))
    await waitFor(() => expect(s.streams).toHaveLength(2))
    expect(s.of(STREAM_PATH)[1].headers['Last-Event-ID']).toBe('e1:30')
    expect(s.streams[0].cancelled).toBe(true)
  })

  it('on session_removed: marks the session removed and closes the stream', async () => {
    const s = server([page([message('a', 't1')], 10)])
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    act(() => {
      s.streams[0].event('session_removed', { session_id: ID })
      s.streams[0].event('item', message('late', 't1'), 'e1:99')
    })
    await waitFor(() => expect(result.current.removed).toBe(true))
    expect(result.current.stream).toBe('closed')
    expect(s.streams[0].cancelled).toBe(true)
    expect(result.current.items.map((i) => i.id)).toEqual(['a'])
    await new Promise((r) => setTimeout(r, 30))
    expect(s.of(STREAM_PATH)).toHaveLength(1)
  })

  it('markRemoved (a delete made here) marks the session removed and closes the stream', async () => {
    const s = server([page([message('a', 't1')], 10)])
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    act(() => result.current.markRemoved())
    await waitFor(() => expect(result.current.removed).toBe(true))
    expect(result.current.stream).toBe('closed')
    expect(s.streams[0].cancelled).toBe(true)
    await new Promise((r) => setTimeout(r, 30))
    expect(s.of(STREAM_PATH)).toHaveLength(1)
  })

  it('a 404 from the page marks the session removed and opens no stream', async () => {
    const s = server([404])
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.removed).toBe(true))
    expect(result.current.loading).toBe(false)
    expect(result.current.stream).toBe('closed')
    expect(s.of(STREAM_PATH)).toHaveLength(0)
  })

  it('a 404 from the stream marks the session removed', async () => {
    const t = routed((call) => {
      if (call.path.startsWith('/api/stream/')) return json({ code: 'not_found', message: 'no' }, 404)
      if (/\/(queue|scheduled-turns)$/.test(call.path)) return json([])
      if (call.path.endsWith('/catalog')) return json(catalog('m1'))
      return json(page([message('a', 't1')], 10))
    })
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: t.wrapper })
    await waitFor(() => expect(result.current.removed).toBe(true))
    expect(result.current.stream).toBe('closed')
  })

  it('another refusal from the stream ends it with an error, not removed', async () => {
    const t = routed((call) => {
      if (call.path.startsWith('/api/stream/')) return json({ code: 'invalid', message: 'no' }, 400)
      if (/\/(queue|scheduled-turns)$/.test(call.path)) return json([])
      if (call.path.endsWith('/catalog')) return json(catalog('m1'))
      return json(page([], 10))
    })
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: t.wrapper })
    await waitFor(() => expect(result.current.error).not.toBeNull())
    expect(result.current.removed).toBe(false)
    expect(result.current.stream).toBe('closed')
  })

  it('on catalog_changed: the catalogue is replaced, with no fetch', async () => {
    const s = server([page([], 10)])
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.catalog?.model).toBe('m1'))
    const fetches = s.fetch.mock.calls.length
    act(() => s.streams[0].event('catalog_changed', catalog('m2')))
    await waitFor(() => expect(result.current.catalog?.model).toBe('m2'))
    expect(s.fetch.mock.calls.length).toBe(fetches)
  })

  it('a catalogue fetched before a catalog_changed never replaces it', async () => {
    let release: (r: Response) => void = () => {}
    const streams: LiveStream[] = []
    const t = routed((call) => {
      if (call.path.endsWith('/catalog')) return new Promise<Response>((r) => (release = r))
      if (call.path.startsWith('/api/stream/')) {
        const live = liveStream()
        streams.push(live)
        return live.response
      }
      return json(page([], 10))
    })
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: t.wrapper })
    await waitFor(() => expect(streams).toHaveLength(1))
    act(() => streams[0].event('catalog_changed', catalog('new')))
    await waitFor(() => expect(result.current.catalog?.model).toBe('new'))
    await act(async () => release(json(catalog('old'))))
    expect(result.current.catalog?.model).toBe('new')
  })

  it('setCatalog (a config answer) replaces the catalogue', async () => {
    const s = server([page([], 10)])
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.catalog?.model).toBe('m1'))
    act(() => result.current.setCatalog(catalog('m3')))
    expect(result.current.catalog?.model).toBe('m3')
  })

  it('loadOlder does nothing when nothing is older', async () => {
    const s = server([page([message('a', 't1')], 10, false)])
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    await act(() => result.current.loadOlder())
    expect(s.of(PAGE_PATH)).toHaveLength(1)
  })

  it('an older page that comes after a resync is dropped', async () => {
    let release: (r: Response) => void = () => {}
    const pages = [page([message('c', 't3')], 10, true), page([message('x', 't9')], 20, false)]
    const streams: LiveStream[] = []
    const t = routed((call) => {
      if (call.path.includes('before_turn')) return new Promise<Response>((r) => (release = r))
      if (/\/(queue|scheduled-turns)$/.test(call.path)) return json([])
      if (call.path.endsWith('/catalog')) return json(catalog('m1'))
      if (call.path.startsWith('/api/stream/')) {
        const live = liveStream()
        streams.push(live)
        return live.response
      }
      return json(pages.length > 1 ? pages.shift()! : pages[0])
    })
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: t.wrapper })
    await waitFor(() => expect(streams).toHaveLength(1))
    let older: Promise<boolean> = Promise.resolve(false)
    act(() => {
      older = result.current.loadOlder()
    })
    act(() => streams[0].send('event: resync_required\ndata: {}\n\n'))
    await waitFor(() => expect(result.current.items.map((i) => i.id)).toEqual(['x']))
    await act(async () => {
      release(json(page([message('a', 't1')], 10, false)))
      await older
    })
    expect(result.current.items.map((i) => i.id)).toEqual(['x'])
    expect(result.current.loadingOlder).toBe(false)
  })

  it('fetches a failed first page again, then opens', async () => {
    const s = server([503, page([message('a', 't1')], 10)])
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    expect(s.of(PAGE_PATH)).toHaveLength(2)
    expect(result.current.error).toBeNull()
  })

  it('closes the stream on unmount', async () => {
    const s = server([page([], 10)])
    const { result, unmount } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    unmount()
    await waitFor(() => expect(s.streams[0].cancelled).toBe(true))
  })

  it('a refused first page shows its error and is not fetched again', async () => {
    const s = server([400, page([], 10)])
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.error).not.toBeNull())
    expect(result.current.stream).toBe('closed')
    expect(result.current.removed).toBe(false)
    await new Promise((r) => setTimeout(r, 30))
    expect(s.of(PAGE_PATH)).toHaveLength(1)
  })

  it('a first page that is not a page is fetched again', async () => {
    let n = 0
    const t = routed((call) => {
      if (/\/(queue|scheduled-turns)$/.test(call.path)) return json([])
      if (call.path.endsWith('/catalog')) return json(catalog('m1'))
      if (call.path.startsWith('/api/stream/')) return liveStream().response
      return json(n++ === 0 ? { nope: true } : page([message('a', 't1')], 10))
    })
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: t.wrapper })
    await waitFor(() => expect(result.current.items.map((i) => i.id)).toEqual(['a']))
    expect(n).toBe(2)
  })

  it('the wait before a refetch starts short again after a page comes', async () => {
    const retryMs = vi.fn(() => 5)
    const s = server([503, page([message('a', 't1')], 10), 503, page([message('b', 't1')], 20)])
    const { result } = renderHook(() => useSessionItems(ID, { ...FAST, retryMs }), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    act(() => s.streams[0].send('event: resync_required\ndata: {}\n\n'))
    await waitFor(() => expect(result.current.items.map((i) => i.id)).toEqual(['b']))
    expect(retryMs.mock.calls).toEqual([[0], [0]])
  })

  it('an older page answered 404 marks the session removed', async () => {
    const s = server([page([message('c', 't3')], 10, true)], { older: { t3: 404 } })
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    await act(() => result.current.loadOlder())
    expect(result.current.removed).toBe(true)
    expect(s.streams[0].cancelled).toBe(true)
  })

  it('an older page answered 400 (the turn is gone) resyncs', async () => {
    const s = server([page([message('c', 't3')], 10, true), page([message('x', 't9')], 20)], { older: { t3: 400 } })
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    await act(() => result.current.loadOlder())
    await waitFor(() => expect(result.current.items.map((i) => i.id)).toEqual(['x']))
    expect(result.current.error).toBeNull()
  })

  /** A server whose first page comes at once and whose later first pages
   *  and older pages are held until the test answers them. */
  function heldServer(first: ItemPage) {
    const pages: ((r: Response) => void)[] = []
    const older: ((r: Response) => void)[] = []
    const streams: LiveStream[] = []
    let firstPages = 0
    const t = routed((call) => {
      if (call.path.includes('before_turn')) return new Promise<Response>((r) => older.push(r))
      if (/\/(queue|scheduled-turns)$/.test(call.path)) return json([])
      if (call.path.endsWith('/catalog')) return json(catalog('m1'))
      if (call.path.startsWith('/api/stream/')) {
        const live = liveStream()
        streams.push(live)
        return live.response
      }
      firstPages++
      return firstPages === 1 ? json(first) : new Promise<Response>((r) => pages.push(r))
    })
    const live = () => streams.filter((s) => !s.cancelled)
    return { ...t, pages, older, streams, live, firstPages: () => firstPages }
  }

  const settle = () => new Promise((r) => setTimeout(r, 50))

  it('a resync while an older page is answered 400 leaves one stream open, and none after unmount', async () => {
    const s = heldServer(page([message('c', 't3')], 10, true))
    const { result, unmount } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    let older: Promise<boolean> = Promise.resolve(false)
    act(() => {
      older = result.current.loadOlder()
    })
    await waitFor(() => expect(s.older).toHaveLength(1))
    act(() => s.streams[0].send('event: resync_required\ndata: {}\n\n'))
    await waitFor(() => expect(s.pages).toHaveLength(1))
    // The 400 belongs to the run the resync replaced: it must not resync again.
    await act(async () => {
      s.older[0](json({ code: 'invalid', message: 'gone' }, 400))
      await older
    })
    await act(settle)
    await act(async () => {
      for (const answer of s.pages.splice(0)) answer(json(page([message('x', 't9')], 20, true)))
    })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    await act(settle)
    expect(s.firstPages()).toBe(2)
    expect(s.streams).toHaveLength(2)
    expect(s.live()).toHaveLength(1)
    expect(result.current.items.map((i) => i.id)).toEqual(['x'])
    expect(result.current.loadingOlder).toBe(false)
    unmount()
    await waitFor(() => expect(s.live()).toHaveLength(0))
  })

  it('an older page answered 400 after session_removed opens nothing', async () => {
    const s = heldServer(page([message('c', 't3')], 10, true))
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    let older: Promise<boolean> = Promise.resolve(false)
    act(() => {
      older = result.current.loadOlder()
    })
    await waitFor(() => expect(s.older).toHaveLength(1))
    act(() => s.streams[0].event('session_removed', { session_id: ID }))
    await waitFor(() => expect(result.current.removed).toBe(true))
    await act(async () => {
      s.older[0](json({ code: 'invalid', message: 'gone' }, 400))
      await older
    })
    await act(settle)
    expect(s.firstPages()).toBe(1)
    expect(s.streams).toHaveLength(1)
    expect(s.live()).toHaveLength(0)
    expect(result.current.stream).toBe('closed')
    expect(result.current.loadingOlder).toBe(false)
  })

  it('a resync drops a refetch already waiting to run', async () => {
    // A resync's first page fails (503) and waits to be fetched again; an
    // older page answered 400 then resyncs. The wait is dropped: one fetch.
    let n = 0
    const streams: LiveStream[] = []
    const t = routed((call) => {
      if (call.path.includes('before_turn')) return json({ code: 'invalid', message: 'gone' }, 400)
      if (/\/(queue|scheduled-turns)$/.test(call.path)) return json([])
      if (call.path.endsWith('/catalog')) return json(catalog('m1'))
      if (call.path.startsWith('/api/stream/')) {
        const live = liveStream()
        streams.push(live)
        return live.response
      }
      n++
      if (n === 1) return json(page([message('c', 't3')], 10, true))
      if (n === 2) return json({ code: 'x', message: 'x' }, 503)
      return json(page([message('x', 't9')], 20, true))
    })
    const { result } = renderHook(() => useSessionItems(ID, { ...FAST, retryMs: () => 1000 }), { wrapper: t.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    act(() => streams[0].send('event: resync_required\ndata: {}\n\n'))
    await waitFor(() => expect(n).toBe(2))
    await waitFor(() => expect(result.current.error).not.toBeNull())
    await act(() => result.current.loadOlder())
    // This resync follows the first with no stream opened between: it waits
    // `retryMs(0)` too (`ResyncBackoff`), after the dropped refetch's wait.
    await waitFor(() => expect(result.current.items.map((i) => i.id)).toEqual(['x']), { timeout: 3000 })
    // Past the dropped refetch's wait: it never fetches.
    await act(() => new Promise((r) => setTimeout(r, 1200)))
    expect(n).toBe(3)
  })
})

it.each(['queued', 'uncertain'])('a %s queue stream snapshot wins over a delayed initial GET and reaches both windows', async state => {
  const pending = deferred<Response>()
  const streams: LiveStream[] = []
  const fixture = routed(call => {
    if (call.path.endsWith('/queue')) return pending.promise
    if (call.path.endsWith('/scheduled-turns')) return json([])
    if (call.path.endsWith('/catalog')) return json(catalog('model'))
    if (call.path.includes('/api/stream/')) { const live = liveStream(); streams.push(live); return live.response }
    return json(page([], 1))
  })
  const one = new SessionItemsController(fixture.client, ID, () => undefined)
  const two = new SessionItemsController(fixture.client, ID, () => undefined)
  one.start(); two.start()
  try {
    await waitFor(() => expect(streams).toHaveLength(2))
    const queued = [{ id: 'q', state, reason: state === 'uncertain' ? 'Check the transcript before sending again.' : null, content: [{ type: 'text', text: 'From another window' }] }]
    for (const stream of streams) stream.event('queue_changed', queued, 'e1:2')
    await waitFor(() => expect(one.getSnapshot().queue).toEqual(queued))
    await waitFor(() => expect(two.getSnapshot().queue).toEqual(queued))
    pending.resolve(json([]))
    await new Promise(resolve => setTimeout(resolve, 0))
    expect(one.getSnapshot().queue).toEqual(queued)
    expect(two.getSnapshot().queue).toEqual(queued)
    for (const stream of streams) stream.event('queue_changed', [], 'e1:3')
    await waitFor(() => expect(one.getSnapshot().queue).toEqual([]))
    await waitFor(() => expect(two.getSnapshot().queue).toEqual([]))
  } finally { one.stop(); two.stop() }
})

it('takes scheduled turns from the stream over a delayed initial GET', async () => {
  const pending = deferred<Response>()
  let stream: LiveStream | undefined
  const fixture = routed(call => {
    if (call.path.endsWith('/scheduled-turns')) return pending.promise
    if (call.path.endsWith('/queue')) return json([])
    if (call.path.endsWith('/catalog')) return json(catalog('model'))
    if (call.path.includes('/api/stream/')) { stream = liveStream(); return stream.response }
    return json(page([], 1))
  })
  const one = new SessionItemsController(fixture.client, ID, () => undefined)
  one.start()
  try {
    await waitFor(() => expect(stream).toBeDefined())
    const turns = [{ id: 't', at: 1, created_at: 0, text: 'Check CI', in_a_row: 1, edited: false }]
    stream!.event('scheduled_changed', turns, 'e1:2')
    await waitFor(() => expect(one.getSnapshot().scheduled).toEqual(turns))
    pending.resolve(json([]))
    await new Promise(resolve => setTimeout(resolve, 0))
    expect(one.getSnapshot().scheduled).toEqual(turns)
    stream!.event('scheduled_changed', [], 'e1:3')
    await waitFor(() => expect(one.getSnapshot().scheduled).toEqual([]))
  } finally { one.stop() }
})

// Pages by entries (redesign 2026-12 §5.1).
describe('useSessionItems by entries', () => {
  // An entry's item was made by event 1000 + its number.
  const at = (id: string, entry: number, turn = 't9'): Item => ({ ...message(id, turn, 1, `2026-10-02T10:${String(Math.floor(entry / 60)).padStart(2, '0')}:${String(entry % 60).padStart(2, '0')}.000Z`, 1000 + entry), entry })
  /** Entries `from..=to` of turn `turn`, as `e<entry>`. */
  const range = (from: number, to: number, turn = 't9') => Array.from({ length: to - from + 1 }, (_, i) => at(`e${from + i}`, from + i, turn))
  function entryPage(items: Item[], over: Partial<EntryPage> = {}): EntryPage {
    const older = over.older ?? items[0]?.entry !== 1
    const first = items[0]?.entry ?? 1
    return { items, pinned: [], revision: 10, epoch: 'e1', older, before: older ? `c${first}` : undefined, entries: 300, generation: 1, turn: { group_id: 't9', entry: 1, text: 'Do it', started_at: '2026-10-02T10:00:00.000Z', entries_before: first - 1, entries: 300 }, ...over }
  }
  /** A server by entries: the newest page(s) in turn, older pages by the
   *  cursor `c<entry>` (the entries before `<entry>`, `entries` of them),
   *  answered from `all`; `fail` answers a cursor with a status or an
   *  error body. */
  function entriesServer(all: Item[], options: { first?: (EntryPage | number)[]; fail?: Record<string, number | { status: number; code: string }>; hold?: Record<string, Promise<Response>> } = {}) {
    const first = [...(options.first ?? [])]
    const answer = (value: EntryPage | number) => (typeof value === 'number' ? json({ code: value === 503 ? 'index_building' : 'x', message: 'x' }, value) : json(value))
    const s = server([page([message('legacy', 't9')], 10, true)], {
      entries: (url) => {
        const before = url.searchParams.get('before')
        const n = Number(url.searchParams.get('entries'))
        if (before === null) return first.length ? answer(first.length > 1 ? first.shift()! : first[0]) : json(entryPage(all.slice(-n)))
        const held = options.hold?.[before]
        if (held) return held
        const fail = options.fail?.[before]
        if (fail !== undefined) return typeof fail === 'number' ? answer(fail) : json({ code: fail.code, message: 'x' }, fail.status)
        const to = Number(before.slice(1))
        const items = all.filter(item => item.entry! < to).slice(-n)
        return json(entryPage(items))
      },
    })
    return s
  }

  it('opens with the newest 100 entries, and the stream from the page’s anchor', async () => {
    const s = entriesServer(range(1, 250))
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    expect(s.entriesOf().map(u => u.search)).toEqual(['?entries=100'])
    expect(result.current.mode).toBe('entries')
    expect(result.current.items).toHaveLength(100)
    expect(result.current.items[0].id).toBe('e151')
    expect(result.current.older).toBe(true)
    expect(result.current.turn?.entries_before).toBe(150)
    expect(result.current.indexing).toBe(false)
    expect(s.of(STREAM_PATH)[0].headers['Last-Event-ID']).toBe('e1:10')
    // No page by turns was asked for.
    expect(s.of(PAGE_PATH)).toHaveLength(0)
  })

  it('loads the 100 entries before the first held by cursor, none twice, down to the start', async () => {
    const s = entriesServer(range(1, 250))
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    await act(() => result.current.loadOlder())
    expect(s.entriesOf()[1].search).toBe('?entries=100&before=c151')
    expect(result.current.items).toHaveLength(200)
    expect(result.current.items[0].id).toBe('e51')
    expect(result.current.turn?.entries_before).toBe(50)
    await act(() => result.current.loadOlder())
    expect(s.entriesOf()[2].search).toBe('?entries=100&before=c51')
    expect(result.current.items.map(i => i.id)).toEqual(range(1, 250).map(i => i.id))
    expect(result.current.older).toBe(false)
    // Nothing older: no request.
    await act(() => result.current.loadOlder())
    expect(s.entriesOf()).toHaveLength(3)
    expect(result.current.loads).toBe(1)
  })

  it('a failed older page is not asked for again until “Try again”', async () => {
    vi.useFakeTimers()
    try {
      const s = entriesServer(range(1, 250), { fail: { c151: 500 } })
      const controller = new SessionItemsController(s.client, ID, () => undefined, FAST)
      controller.start()
      await vi.advanceTimersByTimeAsync(0)
      expect(controller.getSnapshot().store.items).toHaveLength(100)
      await controller.loadOlder()
      expect(controller.getSnapshot().olderError).toBe(true)
      expect(controller.getSnapshot().loadingOlder).toBe(false)
      // The view's page error is not a session error.
      expect(controller.getSnapshot().error).toBeNull()
      await vi.advanceTimersByTimeAsync(60_000)
      expect(s.entriesOf()).toHaveLength(2)
      // Scrolling asks again? No: `loadOlder` while in error still asks
      // (the view withholds it); “Try again” clears the error first.
      delete (s as unknown as { fail?: unknown }).fail
      const ok = await controller.retryOlder()
      expect(ok).toBe(false)
      expect(controller.getSnapshot().olderError).toBe(true)
      controller.stop()
    } finally { vi.useRealTimers() }
  })

  it('“Try again” after a failure loads the page', async () => {
    let failures = 1
    const s = server([page([message('legacy', 't9')], 10, true)], {
      entries: (url) => {
        const before = url.searchParams.get('before')
        if (before === null) return json(entryPage(range(151, 250)))
        if (failures-- > 0) return json({ code: 'x', message: 'x' }, 500)
        return json(entryPage(range(51, 150)))
      },
    })
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    await act(() => result.current.loadOlder())
    expect(result.current.olderError).toBe(true)
    await act(() => result.current.retryOlder())
    expect(result.current.olderError).toBe(false)
    expect(result.current.items).toHaveLength(200)
  })

  it('a stale cursor reads the newest page afresh once; a second in a row is a failure, with no loop', async () => {
    const s = entriesServer(range(1, 250), { fail: { c151: { status: 400, code: 'stale_cursor' } } })
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    await act(() => result.current.loadOlder())
    await waitFor(() => expect(result.current.loads).toBe(2))
    // The newest page again, nothing older; the stream stayed.
    expect(s.entriesOf().map(u => u.search)).toEqual(['?entries=100', '?entries=100&before=c151', '?entries=100'])
    expect(result.current.olderError).toBe(false)
    expect(result.current.items).toHaveLength(100)
    expect(s.of(STREAM_PATH)).toHaveLength(1)
    await act(() => result.current.loadOlder())
    expect(result.current.olderError).toBe(true)
    expect(s.entriesOf()).toHaveLength(4)
    expect(result.current.loads).toBe(2)
  })

  it('while the index is built: the page by turns, then the page by entries behind it, switched to when the view says', async () => {
    vi.useFakeTimers()
    try {
      let building = 2
      const s = server([page([message('a', 't8'), message('b', 't9'), message('c', 't9')], 10, true)], {
        entries: () => {
          if (building-- > 0) return new Response(JSON.stringify({ code: 'index_building', message: 'x' }), { status: 503, headers: { 'Content-Type': 'application/json', 'Retry-After': '2' } })
          return json(entryPage([at('b', 151), at('c', 152)], { older: true, before: 'c151', revision: 11 }))
        },
      })
      const controller = new SessionItemsController(s.client, ID, () => undefined, FAST)
      controller.start()
      await vi.advanceTimersByTimeAsync(0)
      const snap = () => controller.getSnapshot()
      expect(snap().store.mode).toBe('turns')
      expect(snap().store.items.map(i => i.id)).toEqual(['a', 'b', 'c'])
      expect(snap().indexing).toBe(true)
      expect(snap().loading).toBe(false)
      expect(s.entriesOf()).toHaveLength(1)
      // Retry-After: 2 s, then again.
      await vi.advanceTimersByTimeAsync(1999)
      expect(s.entriesOf()).toHaveLength(1)
      await vi.advanceTimersByTimeAsync(1)
      expect(s.entriesOf()).toHaveLength(2)
      expect(snap().ready).toBe(false)
      // Retry-After again, but never sooner than the wait grown (4 s).
      await vi.advanceTimersByTimeAsync(2000)
      expect(s.entriesOf()).toHaveLength(2)
      await vi.advanceTimersByTimeAsync(2000)
      expect(s.entriesOf()).toHaveLength(3)
      expect(snap().ready).toBe(true)
      expect(snap().store.mode).toBe('turns')
      // The stream brought something meanwhile.
      s.streams[0].event('item', message('d', 't9', 12), 'e1:12')
      await vi.advanceTimersByTimeAsync(0)
      // The view's first shown row is `a`, which the page by entries does
      // not hold: no switch yet.
      expect(controller.switchTo('a')).toBe(false)
      expect(snap().store.mode).toBe('turns')
      expect(controller.switchTo('b')).toBe(true)
      expect(snap().store.mode).toBe('entries')
      expect(snap().store.items.map(i => i.id)).toEqual(['b', 'c', 'd'])
      expect(snap().indexing).toBe(false)
      expect(snap().ready).toBe(false)
      // Not a new first page: the view keeps its window.
      expect(snap().loads).toBe(1)
      // Older pages go by cursor from here.
      s.calls.length = 0
      void controller.loadOlder()
      await vi.advanceTimersByTimeAsync(0)
      expect(s.entriesOf().map(u => u.search)).toEqual(['?entries=100&before=c151'])
      controller.stop()
      expect(vi.getTimerCount()).toBe(0)
    } finally { vi.useRealTimers() }
  })

  it('an index that is unavailable leaves the session by turns, asking nothing more', async () => {
    vi.useFakeTimers()
    try {
      const s = server([page([message('a', 't8')], 10, true)])
      const controller = new SessionItemsController(s.client, ID, () => undefined, FAST)
      controller.start()
      await vi.advanceTimersByTimeAsync(0)
      expect(controller.getSnapshot().store.mode).toBe('turns')
      expect(controller.getSnapshot().indexing).toBe(false)
      await vi.advanceTimersByTimeAsync(600_000)
      expect(s.entriesOf()).toHaveLength(1)
      controller.stop()
    } finally { vi.useRealTimers() }
  })

  it('gives up probing after the timing’s last wait', async () => {
    vi.useFakeTimers()
    try {
      const s = server([page([message('a', 't8')], 10, true)], { entries: () => json({ code: 'index_building', message: 'x' }, 503) })
      const controller = new SessionItemsController(s.client, ID, () => undefined, { ...FAST, probeMs: attempt => (attempt < 2 ? 10 : undefined) })
      controller.start()
      await vi.advanceTimersByTimeAsync(0)
      expect(controller.getSnapshot().indexing).toBe(true)
      await vi.advanceTimersByTimeAsync(100)
      expect(s.entriesOf()).toHaveLength(3)
      expect(controller.getSnapshot().indexing).toBe(false)
      controller.stop()
    } finally { vi.useRealTimers() }
  })

  it('gives up probing when the attempts run out, whatever Retry-After the server names', async () => {
    vi.useFakeTimers()
    try {
      const s = server([page([message('a', 't8')], 10, true)], {
        entries: () => new Response(JSON.stringify({ code: 'index_building', message: 'x' }), { status: 503, headers: { 'Content-Type': 'application/json', 'Retry-After': '2' } }),
      })
      const controller = new SessionItemsController(s.client, ID, () => undefined, { ...FAST, probeMs: attempt => (attempt < 2 ? 10 : undefined) })
      controller.start()
      await vi.advanceTimersByTimeAsync(0)
      expect(controller.getSnapshot().indexing).toBe(true)
      // Two probes, each after the server's two seconds (longer than the
      // timing's wait), then no more: the attempts are spent.
      await vi.advanceTimersByTimeAsync(600_000)
      expect(s.entriesOf()).toHaveLength(3)
      expect(controller.getSnapshot().indexing).toBe(false)
      controller.stop()
      expect(vi.getTimerCount()).toBe(0)
    } finally { vi.useRealTimers() }
  })

  it('loadUntil loads pages of up to 1,000 until the entry is held, with progress, and stops when asked', async () => {
    const all = range(1, 2500)
    const held = deferred<Response>()
    const s = entriesServer(all, { hold: { c1401: held.promise } })
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    expect(result.current.items[0].entry).toBe(2401)
    let reached!: Promise<unknown>
    act(() => { reached = result.current.loadUntil(1200) })
    await waitFor(() => expect(result.current.items[0].entry).toBe(1401))
    // The first page: a thousand; then what is left to the target, at least a hundred.
    expect(s.entriesOf().slice(1).map(u => u.search)).toEqual(['?entries=1000&before=c2401', '?entries=201&before=c1401'])
    expect(result.current.jump).toEqual({ target: 1200, loaded: 1000, total: 1201 })
    act(() => result.current.cancelJump())
    expect(result.current.jump).toBeNull()
    await act(async () => { held.resolve(json(entryPage(all.filter(i => i.entry! < 1401).slice(-201)))); expect(await reached).toBeUndefined() })
    // The page that was in flight is still taken (nothing is lost), but the jump went no further.
    await waitFor(() => expect(result.current.items[0].entry).toBe(1200))
    expect(s.entriesOf()).toHaveLength(3)
    // Already held: no request.
    await act(async () => expect((await result.current.loadUntil(1500))?.entry).toBe(1500))
    expect(s.entriesOf()).toHaveLength(3)
  })

  it('stream events during an older page’s load: no duplicates, no gaps', async () => {
    const all = range(1, 250)
    const held = deferred<Response>()
    const s = entriesServer(all, { hold: { c151: held.promise } })
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    act(() => { void result.current.loadOlder() })
    await waitFor(() => expect(result.current.loadingOlder).toBe(true))
    act(() => {
      s.streams[0].event('item', { ...message('e250', 't9', 11), text: 'changed' }, 'e1:11')
      s.streams[0].event('item', { ...at('e251', 251), version: 12 }, 'e1:12')
    })
    await waitFor(() => expect(result.current.items.at(-1)?.id).toBe('e251'))
    await act(async () => { held.resolve(json(entryPage(all.filter(i => i.entry! < 151).slice(-100)))) })
    await waitFor(() => expect(result.current.loadingOlder).toBe(false))
    const ids = result.current.items.map(i => i.id)
    expect(ids).toEqual([...range(51, 250).map(i => i.id), 'e251'])
    expect(new Set(ids).size).toBe(ids.length)
    expect((result.current.items.find(i => i.id === 'e250') as Item & { text: string }).text).toBe('changed')
  })

  it('a page whose read again fails is not applied, and “Try again” asks for the same page', async () => {
    const all = range(1, 250)
    const held = deferred<Response>()
    let reads = 0
    const s = server([page([message('legacy', 't9')], 10, true)], {
      entries: (url) => {
        const before = url.searchParams.get('before')
        if (before === null) return json(entryPage(all.slice(-100)))
        reads++
        if (reads === 1) return held.promise
        if (reads === 2) return json({ code: 'x', message: 'x' }, 500)
        return json(entryPage(all.filter(i => i.entry! < 151).slice(-100)))
      },
    })
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    act(() => { void result.current.loadOlder() })
    await waitFor(() => expect(result.current.loadingOlder).toBe(true))
    act(() => {
      for (let i = 1; i <= ASIDE_MAX + 1; i++) s.streams[0].event('item', message(`x${i}`, 't1', 1, '2026-10-02T09:00:00.000Z', i), `e1:${10 + i}`)
      s.streams[0].event('item', at('e251', 251), 'e1:300')
    })
    await waitFor(() => expect(result.current.items.at(-1)?.id).toBe('e251'))
    await act(async () => { held.resolve(json(entryPage(all.filter(i => i.entry! < 151).slice(-100)))) })
    await waitFor(() => expect(result.current.loadingOlder).toBe(false))
    // The first read came back, the second failed: nothing of either is
    // applied, the cursor stands where it was.
    expect(result.current.olderError).toBe(true)
    expect(result.current.items[0].id).toBe('e151')
    expect(s.entriesOf().map(u => u.search)).toEqual(['?entries=100', '?entries=100&before=c151', '?entries=100&before=c151'])
    await act(() => result.current.retryOlder())
    expect(s.entriesOf().map(u => u.search).at(-1)).toBe('?entries=100&before=c151')
    expect(result.current.olderError).toBe(false)
    expect(result.current.items.map(i => i.id)).toEqual([...range(51, 250).map(i => i.id), 'e251'])
  })

  it('a page read again while items kept aside were let go once more is not applied either, and “Try again” asks for it', async () => {
    const all = range(1, 250)
    const first = deferred<Response>(), second = deferred<Response>()
    let reads = 0
    const s = server([page([message('legacy', 't9')], 10, true)], {
      entries: (url) => {
        const before = url.searchParams.get('before')
        if (before === null) return json(entryPage(all.slice(-100)))
        reads++
        if (reads === 1) return first.promise
        if (reads === 2) return second.promise
        return json(entryPage(all.filter(i => i.entry! < 151).slice(-100)))
      },
    })
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    act(() => { void result.current.loadOlder() })
    await waitFor(() => expect(result.current.loadingOlder).toBe(true))
    act(() => {
      for (let i = 1; i <= ASIDE_MAX + 1; i++) s.streams[0].event('item', message(`x${i}`, 't1', 1, '2026-10-02T09:00:00.000Z', i), `e1:${10 + i}`)
      s.streams[0].event('item', at('e251', 251), 'e1:300')
    })
    await waitFor(() => expect(result.current.items.at(-1)?.id).toBe('e251'))
    await act(async () => { first.resolve(json(entryPage(all.filter(i => i.entry! < 151).slice(-100)))) })
    await waitFor(() => expect(reads).toBe(2))
    // Items aside go once more while the page is read again.
    act(() => {
      for (let i = 1; i <= ASIDE_MAX + 1; i++) s.streams[0].event('item', message(`y${i}`, 't1', 1, '2026-10-02T09:00:00.000Z', i), `e1:${400 + i}`)
      s.streams[0].event('item', at('e252', 252), 'e1:700')
    })
    await waitFor(() => expect(result.current.items.at(-1)?.id).toBe('e252'))
    await act(async () => { second.resolve(json(entryPage(all.filter(i => i.entry! < 151).slice(-100)))) })
    await waitFor(() => expect(result.current.loadingOlder).toBe(false))
    // Neither read is applied: the page may lack a change of the items let go.
    expect(result.current.olderError).toBe(true)
    expect(result.current.items[0].id).toBe('e151')
    expect(s.entriesOf().map(u => u.search)).toEqual(['?entries=100', '?entries=100&before=c151', '?entries=100&before=c151'])
    await act(() => result.current.retryOlder())
    expect(s.entriesOf().map(u => u.search).at(-1)).toBe('?entries=100&before=c151')
    expect(result.current.olderError).toBe(false)
    expect(result.current.items[0].id).toBe('e51')
  })

  it('a page read while items kept aside were let go is read again, once', async () => {
    const all = range(1, 250)
    const held = deferred<Response>()
    let reads = 0
    const s = server([page([message('legacy', 't9')], 10, true)], {
      entries: (url) => {
        const before = url.searchParams.get('before')
        if (before === null) return json(entryPage(all.slice(-100)))
        reads++
        if (reads === 1) return held.promise
        return json(entryPage(all.filter(i => i.entry! < 151).slice(-100)))
      },
    })
    const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
    await waitFor(() => expect(result.current.stream).toBe('open'))
    act(() => { void result.current.loadOlder() })
    await waitFor(() => expect(result.current.loadingOlder).toBe(true))
    // The stream: more items from above the loaded range than are kept.
    act(() => {
      for (let i = 1; i <= ASIDE_MAX + 1; i++) s.streams[0].event('item', message(`x${i}`, 't1', 1, '2026-10-02T09:00:00.000Z', i), `e1:${10 + i}`)
      s.streams[0].event('item', at('e251', 251), 'e1:300')
    })
    await waitFor(() => expect(result.current.items.at(-1)?.id).toBe('e251'))
    await act(async () => { held.resolve(json(entryPage(all.filter(i => i.entry! < 151).slice(-100)))) })
    await waitFor(() => expect(result.current.loadingOlder).toBe(false))
    expect(s.entriesOf().map(u => u.search)).toEqual(['?entries=100', '?entries=100&before=c151', '?entries=100&before=c151'])
    expect(result.current.items.map(i => i.id)).toEqual([...range(51, 250).map(i => i.id), 'e251'])
    // The next page is read once: nothing was let go meanwhile.
    await act(() => result.current.loadOlder())
    expect(s.entriesOf()).toHaveLength(4)
  })

  // Older pages read in the background after the first is shown.
  describe('prefetchOlder', () => {
    it('reads the page before the first held with no spinner, and no error when it fails', async () => {
      const all = range(1, 350)
      const held = deferred<Response>()
      const s = entriesServer(all, { hold: { c251: held.promise }, fail: { c151: 500 } })
      const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
      await waitFor(() => expect(result.current.stream).toBe('open'))
      let got!: Promise<boolean>
      act(() => { got = result.current.prefetchOlder() })
      await waitFor(() => expect(result.current.prefetching).toBe(true))
      // In the background: not loading as far as the view can see.
      expect(result.current.loadingOlder).toBe(false)
      expect(s.entriesOf().map(u => u.search)).toEqual(['?entries=100', '?entries=100&before=c251'])
      await act(async () => { held.resolve(json(entryPage(all.filter(i => i.entry! < 251).slice(-100)))); expect(await got).toBe(true) })
      expect(result.current.prefetching).toBe(false)
      expect(result.current.items).toHaveLength(200)
      expect(result.current.items[0].id).toBe('e151')
      expect(result.current.olderError).toBe(false)
      // The next fails: silently, and nothing asks again by itself.
      await act(async () => expect(await result.current.prefetchOlder()).toBe(false))
      expect(result.current.olderError).toBe(false)
      expect(result.current.prefetching).toBe(false)
      expect(result.current.error).toBeNull()
      expect(s.entriesOf()).toHaveLength(3)
      // The reader asks: as if nothing had happened.
      delete (s as unknown as { fail?: unknown }).fail
      await act(async () => expect(await result.current.loadOlder()).toBe(false))
      expect(result.current.olderError).toBe(true)
      expect(s.entriesOf().map(u => u.search).at(-1)).toBe('?entries=100&before=c151')
    })

    it('one in flight is shared: a second call, or the reader scrolling up, sends no second request', async () => {
      const all = range(1, 250)
      const held = deferred<Response>()
      const s = entriesServer(all, { hold: { c151: held.promise } })
      const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
      await waitFor(() => expect(result.current.stream).toBe('open'))
      let first!: Promise<boolean>, second!: Promise<boolean>, asked!: Promise<boolean>
      act(() => { first = result.current.prefetchOlder(); second = result.current.prefetchOlder() })
      await waitFor(() => expect(result.current.prefetching).toBe(true))
      expect(result.current.loadingOlder).toBe(false)
      // The reader scrolls up meanwhile: the page in flight is theirs now.
      act(() => { asked = result.current.loadOlder() })
      expect(result.current.loadingOlder).toBe(true)
      expect(result.current.prefetching).toBe(false)
      expect(s.entriesOf()).toHaveLength(2)
      await act(async () => {
        held.resolve(json(entryPage(all.filter(i => i.entry! < 151).slice(-100))))
        expect(await Promise.all([first, second, asked])).toEqual([true, true, true])
      })
      expect(result.current.loadingOlder).toBe(false)
      expect(result.current.items).toHaveLength(200)
      expect(s.entriesOf()).toHaveLength(2)
    })

    it('a page the reader joined that fails shows the error', async () => {
      const all = range(1, 250)
      const held = deferred<Response>()
      const s = entriesServer(all, { hold: { c151: held.promise } })
      const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
      await waitFor(() => expect(result.current.stream).toBe('open'))
      act(() => { void result.current.prefetchOlder() })
      await waitFor(() => expect(result.current.prefetching).toBe(true))
      let asked!: Promise<boolean>
      act(() => { asked = result.current.loadOlder() })
      await act(async () => { held.resolve(json({ code: 'x', message: 'x' }, 500)); expect(await asked).toBe(false) })
      expect(result.current.olderError).toBe(true)
      expect(result.current.loadingOlder).toBe(false)
      expect(result.current.prefetching).toBe(false)
    })

    it('a stale cursor in the background ends the page quietly: no refresh, and the reader’s own refresh is still to come', async () => {
      const s = entriesServer(range(1, 250), { fail: { c151: { status: 400, code: 'stale_cursor' } } })
      const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
      await waitFor(() => expect(result.current.stream).toBe('open'))
      await act(async () => expect(await result.current.prefetchOlder()).toBe(false))
      await act(async () => expect(await result.current.prefetchOlder()).toBe(false))
      // Nothing refreshed, nothing said: the reader stays where they are.
      expect(s.entriesOf().map(u => u.search)).toEqual(['?entries=100', '?entries=100&before=c151', '?entries=100&before=c151'])
      expect(result.current.loads).toBe(1)
      expect(result.current.olderError).toBe(false)
      expect(result.current.prefetching).toBe(false)
      expect(result.current.items).toHaveLength(100)
      // The reader asks: the newest page afresh, once, as today.
      await act(async () => expect(await result.current.loadOlder()).toBe(false))
      await waitFor(() => expect(result.current.loads).toBe(2))
      expect(s.entriesOf().map(u => u.search).slice(3)).toEqual(['?entries=100&before=c151', '?entries=100'])
      expect(result.current.olderError).toBe(false)
      // A second in a row for the reader is a failure, with no loop.
      await act(async () => expect(await result.current.loadOlder()).toBe(false))
      expect(result.current.olderError).toBe(true)
      expect(result.current.loads).toBe(2)
      expect(s.entriesOf()).toHaveLength(6)
    })

    it('a stale cursor on a page the reader joined refreshes, as for a page of their own', async () => {
      const all = range(1, 250)
      const held = deferred<Response>()
      const s = entriesServer(all, { hold: { c151: held.promise } })
      const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
      await waitFor(() => expect(result.current.stream).toBe('open'))
      act(() => { void result.current.prefetchOlder() })
      await waitFor(() => expect(result.current.prefetching).toBe(true))
      let asked!: Promise<boolean>
      act(() => { asked = result.current.loadOlder() })
      expect(result.current.loadingOlder).toBe(true)
      await act(async () => { held.resolve(json({ code: 'stale_cursor', message: 'x' }, 400)); expect(await asked).toBe(false) })
      await waitFor(() => expect(result.current.loads).toBe(2))
      expect(s.entriesOf().map(u => u.search)).toEqual(['?entries=100', '?entries=100&before=c151', '?entries=100'])
      expect(result.current.olderError).toBe(false)
      expect(result.current.loadingOlder).toBe(false)
    })

    it('a page read while items kept aside were let go is read again, once', async () => {
      const all = range(1, 250)
      const held = deferred<Response>()
      let reads = 0
      const s = server([page([message('legacy', 't9')], 10, true)], {
        entries: (url) => {
          const before = url.searchParams.get('before')
          if (before === null) return json(entryPage(all.slice(-100)))
          reads++
          if (reads === 1) return held.promise
          return json(entryPage(all.filter(i => i.entry! < 151).slice(-100)))
        },
      })
      const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
      await waitFor(() => expect(result.current.stream).toBe('open'))
      let got!: Promise<boolean>
      act(() => { got = result.current.prefetchOlder() })
      await waitFor(() => expect(result.current.prefetching).toBe(true))
      act(() => {
        for (let i = 1; i <= ASIDE_MAX + 1; i++) s.streams[0].event('item', message(`x${i}`, 't1', 1, '2026-10-02T09:00:00.000Z', i), `e1:${10 + i}`)
        s.streams[0].event('item', at('e251', 251), 'e1:300')
      })
      await waitFor(() => expect(result.current.items.at(-1)?.id).toBe('e251'))
      await act(async () => { held.resolve(json(entryPage(all.filter(i => i.entry! < 151).slice(-100)))); expect(await got).toBe(true) })
      expect(s.entriesOf().map(u => u.search)).toEqual(['?entries=100', '?entries=100&before=c151', '?entries=100&before=c151'])
      expect(result.current.items.map(i => i.id)).toEqual([...range(51, 250).map(i => i.id), 'e251'])
    })

    it('a resync, a stop or a removal drops the page in flight', async () => {
      for (const how of ['resync', 'stop', 'removed'] as const) {
        const all = range(1, 250)
        const held = deferred<Response>()
        const s = entriesServer(all, { hold: { c151: held.promise } })
        const { result, unmount } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
        await waitFor(() => expect(result.current.stream).toBe('open'))
        let got!: Promise<boolean>
        act(() => { got = result.current.prefetchOlder() })
        await waitFor(() => expect(result.current.prefetching).toBe(true))
        if (how === 'resync') {
          act(() => s.streams[0].send('event: resync_required\ndata: {}\n\n'))
          await waitFor(() => expect(result.current.loads).toBe(2))
        } else if (how === 'stop') unmount()
        else {
          act(() => s.streams[0].event('session_removed', { session_id: ID }))
          await waitFor(() => expect(result.current.removed).toBe(true))
        }
        // A stopped controller says nothing more (the view is gone).
        if (how !== 'stop') expect(result.current.prefetching).toBe(false)
        await act(async () => { held.resolve(json(entryPage(all.filter(i => i.entry! < 151).slice(-100)))); expect(await got).toBe(false) })
        expect(result.current.items).toHaveLength(100)
        expect(result.current.items[0].id).toBe('e151')
        if (how !== 'stop') unmount()
      }
    })

    it('a jump that starts while a page comes in the background joins it, then goes on by itself', async () => {
      const all = range(1, 600)
      const held = deferred<Response>()
      const s = entriesServer(all, { hold: { c501: held.promise } })
      const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
      await waitFor(() => expect(result.current.stream).toBe('open'))
      act(() => { void result.current.prefetchOlder() })
      await waitFor(() => expect(result.current.prefetching).toBe(true))
      let reached!: Promise<Item | undefined>
      act(() => { reached = result.current.loadUntil(200) })
      expect(result.current.jump).toEqual({ target: 200, loaded: 0, total: 301 })
      // The page in flight is the jump's now: no second request for it.
      expect(result.current.loadingOlder).toBe(true)
      expect(result.current.prefetching).toBe(false)
      expect(s.entriesOf()).toHaveLength(2)
      await act(async () => { held.resolve(json(entryPage(all.filter(i => i.entry! < 501).slice(-100)))) })
      await act(async () => expect((await reached)?.entry).toBe(200))
      expect(s.entriesOf().slice(1).map(u => u.search)).toEqual(['?entries=100&before=c501', '?entries=201&before=c401'])
      expect(result.current.jump).toBeNull()
      expect(result.current.items[0].entry).toBe(200)
    })

    it('asks for nothing when nothing is older, or while the session is read by turns', async () => {
      const s = entriesServer(range(1, 100))
      const { result } = renderHook(() => useSessionItems(ID, FAST), { wrapper: s.wrapper })
      await waitFor(() => expect(result.current.stream).toBe('open'))
      expect(result.current.older).toBe(false)
      await act(async () => expect(await result.current.prefetchOlder()).toBe(false))
      expect(s.entriesOf()).toHaveLength(1)
      const turns = server([page([message('a', 't8'), message('b', 't9')], 10, true)])
      const byTurns = renderHook(() => useSessionItems(ID, FAST), { wrapper: turns.wrapper })
      await waitFor(() => expect(byTurns.result.current.stream).toBe('open'))
      expect(byTurns.result.current.mode).toBe('turns')
      expect(byTurns.result.current.older).toBe(true)
      await act(async () => expect(await byTurns.result.current.prefetchOlder()).toBe(false))
      expect(turns.of(PAGE_PATH)).toHaveLength(1)
      expect(byTurns.result.current.prefetching).toBe(false)
    })
  })
})
