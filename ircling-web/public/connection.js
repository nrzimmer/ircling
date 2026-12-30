// The WebSocket to the daemon: requests with their answers, events, and coming back when it falls.

const VERSION = 1;
const ANSWER_TIMEOUT = 20_000;
const CHECK_TIMEOUT = 4_000;
const MIN_RETRY = 1_000;
const MAX_RETRY = 30_000;

/** An error that the daemon answered, or `lost` if there was no answer. */
export class RequestError extends Error {
  constructor(code, message) {
    super(message);
    this.code = code;
  }
}

export class Connection {
  #socket = null;
  #waiting = new Map();
  #nextId = 1;
  #retry = null;
  #retryWait = MIN_RETRY;
  /** Should be connected, or trying to */
  #active = false;

  /** `on` has the functions connecting(), greeted(hello), event(event), lost(reason, retry) and refused(code, message). */
  constructor(url, on) {
    this.url = url;
    this.on = on;
    /** The daemon accepted us */
    this.ready = false;
  }

  /** The browser sends the cookie of the login by itself. */
  start() {
    this.stop();
    this.#active = true;
    this.#retryWait = MIN_RETRY;
    this.#open();
  }

  stop() {
    this.#active = false;
    clearTimeout(this.#retry);
    this.#drop();
  }

  /** Resolves with the response, or rejects with a RequestError. */
  request(request, timeout = ANSWER_TIMEOUT) {
    if (!this.ready) return Promise.reject(new RequestError("lost", "Not connected to the daemon"));
    return this.#send(request, timeout);
  }

  /** The page came back, or the network changed. The connection may be dead without us knowing. */
  check() {
    if (!this.#active) return;
    if (this.ready) {
      // Any answer will do, even an error
      this.#send({ type: "checksum", conversation: 0, ranges: [] }, CHECK_TIMEOUT).catch(() => {});
    } else if (!this.#socket) {
      clearTimeout(this.#retry);
      this.#open();
    }
  }

  #open() {
    this.on.connecting();
    const socket = new WebSocket(this.url);
    this.#socket = socket;
    socket.onopen = async () => {
      try {
        const hello = await this.#send({ type: "hello", version: VERSION }, ANSWER_TIMEOUT);
        this.ready = true;
        this.#retryWait = MIN_RETRY;
        this.on.greeted(hello);
      } catch (error) {
        if (error.code === "unauthorized" || error.code === "version") {
          this.stop();
          this.on.refused(error.code, error.message);
        } else if (error.code !== "lost") {
          this.#fell(socket, error.message);
        }
      }
    };
    socket.onmessage = ({ data }) => {
      if (socket === this.#socket) this.#receive(JSON.parse(data));
    };
    socket.onclose = ({ code, reason }) => this.#fell(socket, reason || `the connection was closed, with the code ${code}`);
  }

  #send(request, timeout) {
    const socket = this.#socket;
    const id = this.#nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => this.#fell(socket, `no answer in ${timeout / 1000} s`), timeout);
      this.#waiting.set(id, { resolve, reject, timer });
      socket.send(JSON.stringify({ id, request }));
    });
  }

  #receive(message) {
    if (message.type === "event") {
      if (this.ready) this.on.event(message.event);
      return;
    }
    // An error without id is about something that could not be read, which can only be the last one
    const id = message.id ?? this.#nextId - 1;
    const waiting = this.#waiting.get(id);
    if (!waiting) return;
    this.#waiting.delete(id);
    clearTimeout(waiting.timer);
    if (message.type === "error") waiting.reject(new RequestError(message.code, message.message));
    else waiting.resolve(message.response);
  }

  #fell(socket, reason) {
    if (socket !== this.#socket) return;
    this.#drop();
    this.on.lost(reason, this.#retryWait);
    this.#retry = setTimeout(() => this.#open(), this.#retryWait);
    this.#retryWait = Math.min(this.#retryWait * 2, MAX_RETRY);
  }

  #drop() {
    const socket = this.#socket;
    this.#socket = null;
    this.ready = false;
    socket?.close();
    const waiting = [...this.#waiting.values()];
    this.#waiting.clear();
    for (const { reject, timer } of waiting) {
      clearTimeout(timer);
      reject(new RequestError("lost", "The connection to the daemon was lost"));
    }
  }
}
