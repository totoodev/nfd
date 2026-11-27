// TypeScript usage example for @totoodev/nfd.
// Type-checked via `npm run typecheck` (tsc --noEmit).
import {
  pickFile,
  pickFiles,
  pickFolder,
  saveFile,
  type DialogOptions,
  type FileFilter,
  type SaveDialogOptions,
} from "../index.js";

const images: FileFilter = { name: "Images", extensions: ["png", "jpg", "jpeg"] };
const openOptions: DialogOptions = {
  title: "Pick an image",
  filters: [images],
};
const saveOptions: SaveDialogOptions = {
  title: "Save as",
  defaultName: "untitled.png",
  filters: [images],
};

export async function run(): Promise<void> {
  // `string | null` — null means the user cancelled.
  const folder: string | null = await pickFolder({ title: "Pick a folder" });
  const file: string | null = await pickFile(openOptions);
  // `string[] | null` — null means the user cancelled.
  const files: string[] | null = await pickFiles(openOptions);
  const target: string | null = await saveFile(saveOptions);

  console.log({ folder, file, files, target });
}
