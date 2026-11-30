"use client";

import { usePathname } from "next/navigation";

export function Nav({ tenant }: { tenant: string }) {
  const path = usePathname();
  const base = `/s/${encodeURIComponent(tenant)}`;
  const areas = [
    { href: base, label: "Store", on: !path.startsWith(`${base}/manage`) && !path.startsWith(`${base}/inspect`) },
    { href: `${base}/manage`, label: "Manage", on: path.startsWith(`${base}/manage`) },
    { href: `${base}/inspect`, label: "Inspect", on: path.startsWith(`${base}/inspect`) },
  ];
  return (
    <nav>
      {areas.map((a) => (
        <a key={a.href} href={a.href} className={a.on ? "on" : ""}>
          {a.label}
        </a>
      ))}
    </nav>
  );
}
