import releaseData from "./releases.json";

type PackageAsset = { name: string };
type LinuxPreview = {
  tag: string;
  version: string;
  packages: Record<"deb" | "rpm" | "appImage", PackageAsset | null>;
};

export const releases: Omit<typeof releaseData, "linuxPreview"> & { linuxPreview?: LinuxPreview | null } = releaseData;
