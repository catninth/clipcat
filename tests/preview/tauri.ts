import type { MicWarning, Settings } from "../../ui/src/lib/tauri";
import hu from "../../ui/locales/hu.json";
import en from "../../ui/locales/en-US.json";
const params = new URLSearchParams(window.location.search);
const micWarning: MicWarning | null = params.has("micWarning") ? {
  id: 1,
  deviceName: params.get("micName") || "Mikrofon (fifine Microphone)",
  reason: params.get("micWarning") === "unavailable" ? "unavailable" : "missing",
} : null;
let settings: Settings = {
  language: "hu", outputDir: "C:/Users/Ris/Videos/ClipCat", galleryDirs: [], bufferDir: "C:/Users/Ris/AppData/Local/ClipCat/buffer",
  bufferSeconds: 150, bufferStorage: "memory", resolution: "1920x1080", fps: 60, bitrateMbps: 30, codec: "h264",
  captureMode: "monitor", monitorId: "", captureDesktop: true, micMode: "off", micDevice: "default", lastMicDevice: "", lastMicName: "", lastMicFingerprint: "", dismissedMicWarning: "", micVolume: 100, micPttVk: 192, micPttLabel: "ö", hotkeySave: "Alt+F10",
  hotkeyRecord: "Alt+F9", hotkeyReplay: "", hotkeyOpenFolder: "Alt+F11", hotkeyGallery: "Alt+KeyZ", showNotification: true,
  notificationSound: true, autostart: false, keepObsRunning: true, afkTimeoutSeconds: 0, replayEnabled: false, lastClip: null,
};
if (micWarning) {
  settings = { ...settings, micMode: "always", micDevice: "mic-disconnected", lastMicDevice: "mic-disconnected", lastMicName: micWarning.deviceName };
}
const status = { encoder: "obs_nvenc_h264_tex", bufferSeconds: 150, obsInstalled: true, obsRunning: true, replayEnabled: false, replayActive: false, afkPaused: false, bufferSince: 0, recording: false, recordingSince: 0, error: null, micWarning };
export async function invoke(command: string, args?: Record<string, unknown>): Promise<unknown> {
  switch (command) {
    case "get_locale": return { lang: settings.language, messages: settings.language === "hu" ? hu : en };
    case "get_settings": return settings;
    case "save_settings": settings = args?.settings as Settings; return "";
    case "get_status": return status;
    case "get_update_state": return { current: "0.4.1", phase: "latest", version: null, notes: null, progress: null, error: null };
    case "list_clips": return params.has("clip") ? [{ path: params.get("clip"), name: "Sample.mp4", game: "Game", size: 1024 ** 2, created: 1_700_000_000, modified: 1_700_000_000 }] : [];
    // The preview serves the sample by path, so the path doubles as the playback token
    case "start_playback": return args?.path;
    case "resolve_playback": return args?.path;
    case "export_clip_range":
      throw new Error(settings.language === "hu" ? "A szakasz mentéséhez nyisd meg a ClipCat asztali alkalmazást." : "Open the ClipCat desktop app to save the selection.");
    case "list_mics": return [
      { id: "mic-usb", name: "Mikrofon (fifine Microphone)", isDefault: true },
      { id: "mic-headset", name: "Fejhallgató mikrofonja (SteelSeries Arctis Nova 5)", isDefault: false },
    ];
    case "list_monitors": return [
      { deviceId: "display-primary", name: "Dell U2723QE", width: 3840, height: 2160, primary: true },
      { deviceId: "display-secondary", name: "Dell U2415", width: 1920, height: 1200, primary: false },
    ];
    case "disk_buffer_available": return true;
    case "buffer_budget": return { maxMb: 1024, seconds: args?.seconds };
    case "open_project_link": document.body.dataset.linkTarget = String(args?.target); return;
    default: return null;
  }
}
export async function listen() { return () => {}; }
export const convertFileSrc = (path: string) => path;
