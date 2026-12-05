import releaseData from "./releases.json";

type PackageAsset = { name: string };
type PackageSet<K extends string> = Record<K, PackageAsset | null>;
type Preview = { tag: string; version: string };
type LinuxPackages = PackageSet<"deb" | "rpm" | "appImage">;

interface ReleaseData {
  tag: string;
  version: string;
  page: string;
  source: string;
  checksums: PackageAsset | null;
  windowsPreview?: Preview | null;
  linuxPreview?: (Preview & { packages: LinuxPackages }) | null;
  support: PackageSet<"windows" | "macos" | "linux">;
  platforms: {
    windows: PackageSet<"portable" | "nsis" | "msi">;
    macos: PackageSet<"dmg">;
    linux: LinuxPackages;
  };
}

export const releases: ReleaseData = releaseData;
