import { emptyProfile, LocalProfile } from "@t3tools/client-runtime/local-profile";
import { getLocalStorageItem, useLocalStorage } from "./useLocalStorage";

const key = "cadre:profile:v1";

export function readLocalProfile() {
  return getLocalStorageItem(key, LocalProfile) ?? emptyProfile;
}

export function useLocalProfile() {
  return useLocalStorage(key, emptyProfile, LocalProfile);
}
