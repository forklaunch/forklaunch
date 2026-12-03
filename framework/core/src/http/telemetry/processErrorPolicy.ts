/**
 * What the framework does with an uncaught exception or unhandled rejection.
 *
 * The rule: exit on everything, except a broken network connection.
 *
 *  - An Error whose own `code` says a connection to another server broke
 *    (see TRANSIENT_NETWORK_ERROR_CODES) is logged at error level with its
 *    stack, and the process keeps running. These come from a background
 *    client (an HTTP/2 session, a socket) emitting 'error' with no listener.
 *    The request that owned the connection already fails through its own
 *    promise; exiting would only kill every other in-flight request.
 *  - More than `maxPerWindow` of them (default 20) within `windowMs`
 *    (default one minute) means something is persistently wrong, so the next
 *    one is fatal.
 *  - Anything else (TypeError, RangeError, a string, a wrapped network error)
 *    is logged with its stack and the process exits 1: state may be corrupt,
 *    so the orchestrator should replace the process.
 *
 * Why: on Node 26 (undici 8) global fetch negotiates HTTP/2. On 2026-12-02 a
 * peer closed one shared HTTP/2 session with GOAWAY(STREAM_CLOSED); the
 * session's 'error' had no listener, Node raised ERR_HTTP2_SESSION_ERROR as
 * an uncaught exception, and the framework's handler exited the service.
 */

/**
 * Error codes that mean "a network connection to some other server broke",
 * not "this process has a bug". Only these are ever kept alive.
 *
 * HTTP/2: a session or stream the peer (or the socket under it) closed with
 * an error. Socket: reset, refused, aborted, timed out, host or network
 * unreachable, DNS temporarily failing. undici: its socket-level failures.
 * Deliberately absent: ERR_HTTP2_INVALID_SESSION and the other "you used it
 * wrong" codes, TLS certificate errors (configuration), and any error without
 * a string `code`.
 */
export const TRANSIENT_NETWORK_ERROR_CODES: ReadonlySet<string> = new Set([
  'ERR_HTTP2_SESSION_ERROR',
  'ERR_HTTP2_STREAM_ERROR',
  'ERR_HTTP2_STREAM_CANCEL',
  'ERR_HTTP2_GOAWAY_SESSION',
  'ERR_HTTP2_ERROR',
  'ERR_HTTP2_PING_CANCEL',
  'ECONNRESET',
  'ECONNREFUSED',
  'ECONNABORTED',
  'EPIPE',
  'ETIMEDOUT',
  'EHOSTUNREACH',
  'ENETUNREACH',
  'ENETDOWN',
  'EAI_AGAIN',
  'UND_ERR_SOCKET',
  'UND_ERR_CONNECT_TIMEOUT',
  'UND_ERR_HEADERS_TIMEOUT',
  'UND_ERR_BODY_TIMEOUT'
]);

/**
 * True only for an Error whose own `code` is a transient network code. The
 * `cause` chain is not followed: a programmer error that merely wraps a
 * network failure is still a programmer error.
 */
export function isTransientNetworkError(error: unknown): boolean {
  if (!(error instanceof Error)) return false;
  const code = (error as { code?: unknown }).code;
  return typeof code === 'string' && TRANSIENT_NETWORK_ERROR_CODES.has(code);
}

export type ProcessErrorPolicyOptions = {
  /** Prefix for log lines, e.g. `on worker 123`. */
  label?: string;
  exit?: (code: number) => void;
  now?: () => number;
  /** Transient errors tolerated per window; the next one is fatal. Default 20. */
  maxPerWindow?: number;
  /** Window length in milliseconds. Default 60 000. */
  windowMs?: number;
};

export type ProcessErrorHandlers = {
  uncaughtException: (error: unknown) => void;
  unhandledRejection: (reason: unknown) => void;
};

/**
 * Build the framework's `uncaughtException` / `unhandledRejection` listeners
 * (see the module comment for the rule). Both share one rate window.
 */
export function createProcessErrorHandlers(
  logger: { error: (msg: string, ...args: unknown[]) => void },
  options: ProcessErrorPolicyOptions = {}
): ProcessErrorHandlers {
  const exit = options.exit ?? ((code: number) => process.exit(code));
  const now = options.now ?? Date.now;
  const maxPerWindow = options.maxPerWindow ?? 20;
  const windowMs = options.windowMs ?? 60_000;
  const suffix = options.label ? ` ${options.label}` : '';
  const recent: number[] = [];

  const withinBudget = () => {
    const at = now();
    while (recent.length && at - recent[0]! > windowMs) recent.shift();
    recent.push(at);
    return recent.length <= maxPerWindow;
  };

  const handle = (title: string) => (error: unknown) => {
    const detail = error instanceof Error ? [error] : [];
    if (isTransientNetworkError(error)) {
      const code = (error as { code: string }).code;
      if (withinBudget()) {
        logger.error(
          `${title}${suffix} from a network connection (${code}); process kept alive: ${error}`,
          ...detail
        );
        return;
      }
      logger.error(
        `${title}${suffix}: more than ${maxPerWindow} network connection errors within ${windowMs} ms; exiting: ${error}`,
        ...detail
      );
      exit(1);
      return;
    }
    logger.error(`${title}${suffix}: ${error}`, ...detail);
    exit(1);
  };

  return {
    uncaughtException: handle('Uncaught exception'),
    unhandledRejection: handle('Unhandled rejection')
  };
}
