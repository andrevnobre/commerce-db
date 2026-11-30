"use client";

import { useRouter } from "next/navigation";
import { useEffect, useState } from "react";

/** Re-renders the page's server components every `ms` while on. */
export function AutoRefresh({ ms = 2000 }: { ms?: number }) {
  const router = useRouter();
  const [on, setOn] = useState(true);
  useEffect(() => {
    if (!on) return;
    const timer = setInterval(() => router.refresh(), ms);
    return () => clearInterval(timer);
  }, [on, ms, router]);
  return (
    <label style={{ display: "inline-flex", gap: 6, alignItems: "center" }}>
      <input type="checkbox" checked={on} onChange={(e) => setOn(e.target.checked)} /> live
    </label>
  );
}
