export type Piece = { text: string; kind: "same" | "add" | "del" };

const tokenize = (s: string) => s.match(/\s+|[^\s]+/g) ?? [];

/** Cap the DP table at ~1 MB so very large clipboard texts never freeze or OOM WebView2. */
const MAX_DP_CELLS = 250_000;

/** Word-level diff (LCS) between two texts, keeping whitespace tokens. Deletions come before insertions. */
export function diffWords(a: string, b: string): Piece[] {
  const x = tokenize(a), y = tokenize(b);
  let p = 0;
  while (p < x.length && p < y.length && x[p] === y[p]) p++;
  let xe = x.length, ye = y.length;
  while (xe > p && ye > p && x[xe - 1] === y[ye - 1]) { xe--; ye--; }

  const out: Piece[] = [];
  const push = (text: string, kind: Piece["kind"]) => {
    if (!text) return;
    const last = out[out.length - 1];
    if (last && last.kind === kind) last.text += text;
    else out.push({ text, kind });
  };
  for (let k = 0; k < p; k++) push(x[k], "same");

  const n = xe - p, m = ye - p;
  if (n === 0 || m === 0) {
    for (let i = p; i < xe; i++) push(x[i], "del");
    for (let j = p; j < ye; j++) push(y[j], "add");
  } else if (n * m > MAX_DP_CELLS) {
    push(x.slice(p, xe).join(""), "del");
    push(y.slice(p, ye).join(""), "add");
  } else {
    const stride = m + 1;
    const dp = new Int32Array((n + 1) * stride);
    for (let i = n - 1; i >= 0; i--) {
      const row = i * stride;
      const next = row + stride;
      const xi = x[p + i];
      for (let j = m - 1; j >= 0; j--) {
        dp[row + j] = xi === y[p + j] ? dp[next + j + 1] + 1 : Math.max(dp[next + j], dp[row + j + 1]);
      }
    }
    let i = 0, j = 0;
    while (i < n || j < m) {
      if (i < n && j < m && x[p + i] === y[p + j]) { push(x[p + i], "same"); i++; j++; }
      else if (i < n && (j === m || dp[(i + 1) * stride + j] >= dp[i * stride + j + 1])) { push(x[p + i], "del"); i++; }
      else { push(y[p + j], "add"); j++; }
    }
  }

  for (let k = xe; k < x.length; k++) push(x[k], "same");
  return out;
}

/** Number of separate places that changed (a replaced word counts once). */
export function changeCount(p: Piece[]): number {
  let groups = 0, inChange = false;
  for (const piece of p) {
    if (piece.kind === "same") {
      if (piece.text.trim()) inChange = false;
    } else if (!inChange) {
      groups++;
      inChange = true;
    }
  }
  return groups;
}
