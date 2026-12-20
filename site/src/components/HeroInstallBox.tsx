import { useState } from 'react';
import { Check, Copy } from 'lucide-react';

interface HeroInstallBoxProps {
  command: string;
}

export function HeroInstallBox({ command }: HeroInstallBoxProps) {
  const [copied, setCopied] = useState(false);

  const onCopy = async () => {
    try {
      await navigator.clipboard.writeText(command);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      // Clipboard unavailable.
    }
  };

  return (
    <button
      type="button"
      onClick={onCopy}
      className="font-mono-tech inline-flex h-11 max-w-full cursor-pointer items-center justify-between gap-4 rounded-md border hairline-strong bg-[var(--bg-elevated)] px-4 text-[13px] text-[var(--ink)] transition-colors duration-150 hover:border-[var(--ink-secondary)]"
    >
      <span className="truncate">{command}</span>
      <span className="inline-flex shrink-0 items-center text-[var(--ink-muted)]">
        {copied ? (
          <Check className="h-3.5 w-3.5" style={{ color: 'var(--ok)' }} />
        ) : (
          <Copy className="h-3.5 w-3.5" />
        )}
      </span>
    </button>
  );
}
