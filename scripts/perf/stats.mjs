// Median, P95 and peak summaries used by the performance baseline record.
export function summarize(values, digits = 3) {
  const clean = values.filter(value => typeof value === "number" && Number.isFinite(value))
  if (!clean.length) return null
  const sorted = [...clean].sort((a, b) => a - b)
  const round = value => Number(value.toFixed(digits))
  const pick = p => sorted[Math.min(sorted.length - 1, Math.max(0, Math.ceil(p * sorted.length) - 1))]
  const median = sorted.length % 2
    ? sorted[(sorted.length - 1) / 2]
    : (sorted[sorted.length / 2 - 1] + sorted[sorted.length / 2]) / 2
  const mean = sorted.reduce((sum, value) => sum + value, 0) / sorted.length
  return {
    n: sorted.length,
    median: round(median),
    p95: round(pick(0.95)),
    peak: round(sorted[sorted.length - 1]),
    min: round(sorted[0]),
    mean: round(mean),
    samples: sorted.map(round),
  }
}

export function summarizeMetrics(iterations, metrics) {
  const out = {}
  for (const [name, { extract, unit, digits = 3 }] of Object.entries(metrics)) {
    const values = iterations.map(extract).filter(value => value != null)
    out[name] = { unit, ...summarize(values, digits) }
  }
  return out
}

export function percentile(values, p) {
  const sorted = [...values].sort((a, b) => a - b)
  if (!sorted.length) return null
  return sorted[Math.min(sorted.length - 1, Math.max(0, Math.ceil(p * sorted.length) - 1))]
}
