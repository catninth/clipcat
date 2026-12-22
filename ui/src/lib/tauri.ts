import { convertFileSrc as fileSrc, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export { invoke, listen };
export const convertFileSrc = (path: string) => fileSrc(path, "clipcat");

// Mirror the Rust structures (serde camelCase)

export interface Settings {
  language: "hu" | "en-US";
  outputDir: string;
  galleryDirs: string[];
  bufferSeconds: number;
  bufferStorage: "memory" | "disk";
  bufferDir: string;
  resolution: string;
  fps: number;
  bitrateMbps: number;
  codec: "h264" | "hevc";
  captureMode: "monitor" | "game";
  monitorId: string;
  captureDesktop: boolean;
  afkTimeoutSeconds: number;
  micMode: "off" | "ptt" | "always";
  micDevice: string;
  lastMicDevice: string;
  lastMicName: string;
  lastMicFingerprint: string;
  dismissedMicWarning: string;
  micVolume: number;
  micPttVk: number;
  micPttLabel: string;
  hotkeySave: string;
  hotkeyRecord: string;
  hotkeyReplay: string;
  hotkeyOpenFolder: string;
  hotkeyGallery: string;
  showNotification: boolean;
  notificationSound: boolean;
  autostart: boolean;
  keepObsRunning: boolean;
  replayEnabled: boolean;
  lastClip: string | null;
}

export type HotkeyField = "hotkeySave" | "hotkeyRecord" | "hotkeyReplay" | "hotkeyOpenFolder" | "hotkeyGallery";

export interface Status {
  encoder: string;
  bufferSeconds: number;
  obsInstalled: boolean;
  obsRunning: boolean;
  replayEnabled: boolean;
  replayActive: boolean;
  afkPaused: boolean;
  bufferSince: number;
  recording: boolean;
  recordingSince: number;
  error: string | null;
  micWarning: MicWarning | null;
}

export interface MicWarning {
  id: number;
  deviceName: string;
  reason: "missing" | "unavailable";
}

export interface Clip {
  path: string;
  name: string;
  game: string;
  size: number;
  created: number;
  modified: number;
}

export interface TrimResult {
  clip: Clip;
  originalTrashed: boolean;
  trashError: string | null;
}

export interface Mic {
  id: string;
  name: string;
  isDefault: boolean;
}

export interface Monitor {
  deviceId: string;
  name: string;
  width: number;
  height: number;
  primary: boolean;
}

export interface UpdateState {
  phase: "idle" | "checking" | "latest" | "available" | "downloading" | "installing" | "error";
  current: string;
  version: string | null;
  notes: string | null;
  progress: number | null;
  error: string | null;
}

export interface Toast {
  lang: string;
  kind: "ok" | "error" | "pending";
  title: string;
  detail: string;
}

export type View = "gallery" | "settings";
