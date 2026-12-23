import { Server } from "lucide-react";
import { VendorLogo, detectVendorBrand } from "./VendorLogo";

/** The vendor's mark, or a plain device where there is none. */
export function DeviceIcon({ vendor, name, size = 14 }: { vendor: string | null; name?: string | null; size?: number }) {
  const brand = vendor ? detectVendorBrand(vendor, { name }) : null;
  return brand ? <VendorLogo brand={brand} size={size} /> : <Server size={size} strokeWidth={1.75} aria-hidden />;
}
