// Mock National Bank's logo: a bank temple whose third column is a pencil (it's only a
// mock-up). Two versions, as in frontend/public: "web" (cream and gold on a navy tile)
// for the pages, "print" (navy and gold on paper) for what's printed. The PDF statement
// draws the print one too (services/account-app/src/statement_pdf.rs).

const NAVY = "#1b2a4a";
const GOLD = "#d4a63a";
const CREAM = "#f7f3ea";

function Temple({ ink }: { ink: string }) {
  return (
    <>
      <path d="M32 4 L60 19 H4 Z" fill={ink} />
      <circle cx="32" cy="13.5" r="3.6" fill={GOLD} />
      <path
        d="M30.6 15.4 V11.6 L32 13.6 L33.4 11.6 V15.4"
        fill="none"
        stroke={NAVY}
        strokeWidth="0.9"
        strokeLinejoin="round"
      />
      <rect x="6" y="20" width="52" height="5" fill={ink} />
      <rect x="6" y="22" width="52" height="0.9" fill={GOLD} />
      <g fill={ink}>
        {[10, 21, 46].map((x) => (
          <g key={x}>
            <rect x={x} y="26" width="8" height="2" />
            <rect x={x + 1} y="28" width="6" height="21" />
            <rect x={x} y="49" width="8" height="2" />
          </g>
        ))}
      </g>
      <rect x="35" y="26" width="6" height="3" rx="1" fill="#e07a7a" />
      <rect x="35" y="29" width="6" height="2" fill="#a9b1bd" />
      <rect x="35" y="31" width="6" height="14" fill={GOLD} />
      <rect x="37.4" y="31" width="1.2" height="14" fill="#b8892a" />
      <path d="M35 45 H41 L38 50.2 Z" fill="#ecd3a6" />
      <path d="M37 48.5 H39 L38 50.2 Z" fill={NAVY} />
      <rect x="6" y="51" width="52" height="4" fill={ink} />
      <rect x="2" y="56" width="60" height="4" fill={ink} />
    </>
  );
}

export function Logo({ variant = "web", size = 28 }: { variant?: "web" | "print"; size?: number }) {
  return (
    <svg
      className={`logo logo-${variant}`}
      width={size}
      height={size}
      viewBox="0 0 64 64"
      role="img"
      aria-label="Mock National Bank"
    >
      {variant === "web" ? (
        <>
          <rect width="64" height="64" rx="12" fill={NAVY} />
          <g transform="translate(6 6) scale(0.8125)">
            <Temple ink={CREAM} />
          </g>
        </>
      ) : (
        <Temple ink={NAVY} />
      )}
    </svg>
  );
}

/** The header's brand: the logo and the bank's name, linking home. */
export function Brand() {
  return (
    <a className="brand" href="/" title="Mock National Bank: every function">
      <Logo />
      <span className="brand-name">
        <i>Mock</i> National Bank
      </span>
    </a>
  );
}
