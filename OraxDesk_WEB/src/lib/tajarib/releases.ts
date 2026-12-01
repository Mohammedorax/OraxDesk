import releaseData from "./releases.json";

type PackageAsset = { name: string };
type Preview = { tag: string; version: string };
type LinuxPreview = Preview & {
  packages: Record<"deb" | "rpm" | "appImage", PackageAsset | null>;
};

export const releases: Omit<typeof releaseData, "linuxPreview" | "windowsPreview"> & {
  linuxPreview?: LinuxPreview | null;
  windowsPreview?: Preview | null;
} = releaseData;
