interface RustXngMarkProps {
  className?: string;
}

export function RustXngMark({ className = 'w-5 h-5' }: RustXngMarkProps) {
  return (
    <svg
      viewBox="0 0 64 64"
      fill="none"
      aria-hidden="true"
      className={className}
    >
      <path
        d="M8 15C18 17 26 24 31 30L25 36C20 30 14 25 5 23L8 15Z"
        fill="var(--ink)"
      />
      <path
        d="M39 36C45 43 51 47 59 49L56 57C46 55 38 49 33 42L39 36Z"
        fill="var(--ink)"
      />
      <path
        d="M8 56C22 50 32 34 42 22C47 16 52 12 58 9L56 18C50 22 45 28 38 37C30 47 21 56 10 60L8 56Z"
        fill="var(--accent)"
      />
    </svg>
  );
}
