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
  type TaggedPathResult,
  type TaggedPathsResult,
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

  // With `id`, the result is tagged with the echo of that id — including on
  // cancel, where `path` / `paths` is `null` — so a request/response bridge
  // can match every reply to its request.
  const tagged: TaggedPathResult = await pickFile({ ...openOptions, id: "req-1" });
  const taggedSave: TaggedPathResult = await saveFile({ ...saveOptions, id: 2 });
  const taggedMulti: TaggedPathsResult = await pickFiles({ ...openOptions, id: "req-3" });

  // The id comes back unchanged (`string` stays `string`, `number` stays
  // `number`), so it can be matched with `===`.
  console.log(tagged.id, tagged.path ?? "(cancelled)", taggedSave.id, taggedMulti.paths);
}
