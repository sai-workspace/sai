/** 根据装饰标记和尺寸样式返回 SAI 标识，装饰模式下隐藏无障碍名称。 */
export function BrandMark({
  className,
  decorative = false,
}: {
  className?: string;
  decorative?: boolean;
}) {
  return (
    <svg
      viewBox="0 0 32 32"
      className={className}
      role="img"
      aria-label={decorative ? undefined : "SAI"}
      aria-hidden={decorative || undefined}
    >
      <rect width="32" height="32" rx="10" fill="var(--app-ink)" />
      <path
        d="M18.8 10.6c-1.1-1.1-2.3-1.6-4.4-1.6-2.6 0-4.4 1.3-4.4 3.3 0 5 9.4 2 9.4 7.2 0 2.1-1.9 3.5-4.8 3.5-2.3 0-4.1-.7-5.4-2.1"
        fill="none"
        stroke="white"
        strokeWidth="2.65"
        strokeLinecap="round"
      />
      <circle cx="23" cy="9" r="2" fill="var(--app-brand-amber)" />
    </svg>
  );
}
