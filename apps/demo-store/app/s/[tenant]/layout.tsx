import type { ReactNode } from "react";

import { Nav } from "@/components/Nav";

export default async function TenantLayout({
  children,
  params,
}: {
  children: ReactNode;
  params: Promise<{ tenant: string }>;
}) {
  const tenant = decodeURIComponent((await params).tenant);
  return (
    <>
      <header className="top">
        <div className="bar">
          <a className="brand" href="/">
            commerce-db
          </a>
          <span className="muted">{tenant}</span>
          <form className="search" action={`/s/${encodeURIComponent(tenant)}/search`}>
            <input type="search" name="q" placeholder="Search products" aria-label="Search products" />
          </form>
          <Nav tenant={tenant} />
        </div>
      </header>
      {children}
    </>
  );
}
