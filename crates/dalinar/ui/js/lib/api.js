// Control API client. The UI talks to nothing but the service.

export class ApiError extends Error {
  constructor(status, code, message, details) {
    super(message);
    this.status = status;
    this.code = code;
    // Anything the refusal carries with it: the Launch Profiles a deletion
    // would break, the Instances that are using it (14).
    this.details = details ?? null;
  }
}

// A remote browser's session CSRF token (19), sent on every request that
// changes something. The Host itself has none and needs none.
let csrfToken = null;
export function setCsrfToken(token) { csrfToken = token ?? null; }

async function request(method, path, body) {
  const headers = body === undefined ? {} : { "content-type": "application/json" };
  if (csrfToken && method !== "GET") headers["x-csrf-token"] = csrfToken;
  const resp = await fetch(path, {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const data = resp.headers.get("content-type")?.includes("json") ? await resp.json() : null;
  if (!resp.ok) {
    const err = new ApiError(resp.status, data?.error?.code ?? "http_error",
      data?.error?.message ?? resp.statusText, data?.error);
    // The session ended (logged out elsewhere, password changed, network
    // access switched off and on): back to the login form.
    if (err.code === "login_required") window.dispatchEvent(new CustomEvent("dalinar:login-required"));
    throw err;
  }
  return data;
}

export const api = {
  get: (path) => request("GET", path),
  post: (path, body) => request("POST", path, body),
  put: (path, body) => request("PUT", path, body),
  patch: (path, body) => request("PATCH", path, body),
  delete: (path) => request("DELETE", path),
};
