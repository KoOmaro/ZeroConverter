import { LazyStore } from "@tauri-apps/plugin-store";

let store = new LazyStore("settings.json");

export async function getSetting<T>(key: string): Promise<T | null | undefined> {
  try {
    return await store.get<T>(key);
  } catch (error) {
    // LazyStore retains a rejected load promise. Let the retry open it again.
    store = new LazyStore("settings.json");
    throw error;
  }
}

export async function setSetting<T>(key: string, value: T): Promise<void> {
  await store.set(key, value);
  await store.save();
}
