export function Skeleton({
  label,
  rows = 3,
  variant = 'lines',
}: {
  label: string
  rows?: number
  variant?: 'lines' | 'chat' | 'inline' | 'card'
}) {
  return (
    <span className={'skeleton ' + variant} role="status" aria-label={label} aria-busy="true">
      {Array.from({ length: rows }, (_, i) => (
        <span aria-hidden="true" key={i} />
      ))}
    </span>
  )
}
