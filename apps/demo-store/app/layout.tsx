import type { ReactNode } from "react";

import "./globals.css";

export const metadata = {
  title: "commerce-db demo store",
  description: "Browse, manage and inspect a catalog on commerce-db",
};

export default function RootLayout({ children }: { children: ReactNode }) {
  return (
    <html lang="en">
      <body>{children}</body>
    </html>
  );
}
