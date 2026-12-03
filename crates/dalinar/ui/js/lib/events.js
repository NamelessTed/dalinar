// The streaming channel: ONE EventSource on /api/events for the whole UI.
// Server topics (e.g. "host") arrive as named SSE events with JSON data.
// The latest value of each topic is cached so late subscribers get it at once.

const listeners = new Map(); // topic -> Set<fn>
const latest = new Map(); // topic -> data
const statusListeners = new Set();
let source = null;
let connected = false;

function ensureSource() {
  if (source) return;
  source = new EventSource("/api/events");
  source.onopen = () => setConnected(true);
  source.onerror = () => setConnected(false); // EventSource reconnects by itself
  for (const topic of listeners.keys()) attach(topic);
}

function setConnected(v) {
  if (connected === v) return;
  connected = v;
  for (const fn of statusListeners) fn(v);
}

function attach(topic) {
  source.addEventListener(topic, (ev) => {
    const data = JSON.parse(ev.data);
    latest.set(topic, data);
    for (const fn of listeners.get(topic) ?? []) fn(data);
  });
}

/** Call fn(data) for every value of `topic`. Returns an unsubscribe function. */
export function subscribe(topic, fn) {
  if (!listeners.has(topic)) {
    listeners.set(topic, new Set());
    // The server sends a state topic's current value once, on connect, and
    // EventSource drops named events nobody listens to. So a topic first
    // wanted after connecting (e.g. a page opened later) needs a fresh
    // connection to receive its current value.
    if (source && !latest.has(topic)) {
      source.close();
      source = null;
    }
  }
  ensureSource();
  listeners.get(topic).add(fn);
  if (latest.has(topic)) fn(latest.get(topic));
  return () => listeners.get(topic)?.delete(fn);
}

/** Call fn(connected) whenever the stream connects or drops. */
export function onConnection(fn) {
  ensureSource();
  statusListeners.add(fn);
  fn(connected);
  return () => statusListeners.delete(fn);
}
