export interface Config {
  storage_folder: string;
  preset: number | null;
  custom_minutes: number;
  resolution: string;
  fps: number;
  quality: string;
  codec: string;
  maxwell: boolean;
  container: string;
  monitor: string;
  start_desktop_capture: boolean;
  audio_device: string;
  chat_device: string;
  mic_input: string;
  isolate_discord: boolean;
  auto_chat: boolean;
  mic_gain: number;
  mic_muted: boolean;
  hotkey: string;
  screenshot_hotkey: string;
  screenshot_clipboard: boolean;
  auto_start_windows: boolean;
}
export type Display = {
  id: string;
  name: string;
  device: string;
  width: number;
  height: number;
  hz: number;
  primary: boolean;
};
export type Estimate = {
  bytes: number;
  low: number;
  high: number;
  mode: "Ram" | "Disk";
};
export type Game = { name: string; device: string };
export type Status = {
  kind: string;
  label: string;
  gpu?: { name: string; profile: string; mib: number };
  game?: Game | null;
  mode?: string;
  source?: string;
  message?: string;
  ready?: boolean;
  saving?: boolean;
};
export const size = (bytes: number) =>
  bytes >= 1e9
    ? (bytes / 1e9).toFixed(2) + " GB"
    : (bytes / 1048576).toFixed(1) + " MiB";
