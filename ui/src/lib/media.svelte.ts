// The media library of the selected server: the files, the limits, and the calls that change them.
// One shared copy, so the picker, the Media page and the bulk form show the same list.

import { api, errorText, fetchBinary } from './api';
import type { MediaDeleted, MediaFile, MediaLibrary, MediaRejected, MediaUploaded } from './api-types';
import { fileUrl, originalsOf, variantsOf, type MediaDetail, type MediaItem, type Recipe } from './media';
import { toasts } from './toast.svelte';

class MediaStore {
  /** Every item of the library: the originals and their variants. */
  items = $state.raw<MediaItem[]>([]);
  loaded = $state(false);
  error = $state('');
  /** Largest picture and video the server takes, in bytes. */
  limits = $state({ picture: 16 * 1024 * 1024, video: 500 * 1024 * 1024 });
  cluster = $state(false);
  ffmpeg = $state(true);
  busy = $state(false);

  async load(): Promise<void> {
    try {
      const lib = await api.get<MediaLibrary>('/media');
      this.items = lib.items as MediaItem[];
      this.limits = { picture: lib.limits.max_picture_bytes, video: lib.limits.max_video_bytes };
      this.cluster = lib.cluster;
      this.ffmpeg = lib.ffmpeg;
      this.error = '';
    } catch (e) {
      this.error = errorText(e);
    } finally {
      this.loaded = true;
    }
  }

  /** Sends the files one request each, so a refused file does not hold up the others. */
  async upload(files: File[]): Promise<{ uploaded: MediaFile[]; rejected: MediaRejected[] }> {
    this.busy = true;
    const uploaded: MediaFile[] = [];
    const rejected: MediaRejected[] = [];
    try {
      for (const file of files) {
        const form = new FormData();
        form.append('file', file, file.name);
        try {
          const reply = await api.form<MediaUploaded>('/media', form);
          uploaded.push(...reply.uploaded);
          rejected.push(...reply.rejected);
        } catch (e) {
          rejected.push({ name: file.name, code: 'failed', message: errorText(e) });
        }
      }
    } finally {
      await this.load();
      this.busy = false;
    }
    return { uploaded, rejected };
  }

  /** The originals only (a variant belongs to its original and is not a file of its own in a list). */
  get originals(): MediaItem[] {
    return originalsOf(this.items);
  }

  variantsOf(id: string): MediaItem[] {
    return variantsOf(this.items, id);
  }

  /** One item; an original comes with its variants. */
  async get(id: string): Promise<MediaDetail> {
    return api.get<MediaDetail>(`/media/${encodeURIComponent(id)}`);
  }

  /**
   * Makes a variant of an original: `202` with a new variant that is processing, or `200` with the
   * variant that already has this recipe. Throws `ffmpeg_missing` (422) when the server has no ffmpeg.
   */
  async makeVariant(id: string, recipe: Recipe, name?: string): Promise<MediaItem> {
    const made = await api.post<MediaItem>(`/media/${encodeURIComponent(id)}/variants`, { recipe, ...(name ? { name } : {}) });
    await this.load();
    return made;
  }

  /** Saves the stored file under its display name (`GET /media/{id}/file`; a plain link cannot send the token). */
  async download(item: Pick<MediaItem, 'name' | 'thumbnail_url'>): Promise<void> {
    try {
      const r = await fetchBinary(fileUrl(item));
      if (!r.ok) throw new Error(`The server answered ${r.status}.`);
      const url = URL.createObjectURL(await r.blob());
      const a = document.createElement('a');
      a.href = url;
      a.download = item.name;
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 10_000);
    } catch (e) {
      toasts.show('warn', errorText(e));
    }
  }

  /**
   * Replaces the stored file of an original, keeping its id, name and the streams that use it.
   * Throws `media_has_variants` (409) while it has variants, and `media_format_mismatch` (422)
   * when the new file is another kind or format (PNG for PNG, JPEG for JPEG, a video for a video).
   */
  async replace(id: string, file: File): Promise<MediaFile> {
    const form = new FormData();
    form.append('file', file, file.name);
    this.busy = true;
    try {
      return await api.formPut<MediaFile>(`/media/${encodeURIComponent(id)}/file`, form);
    } finally {
      await this.load();
      this.busy = false;
    }
  }

  async rename(id: string, name: string): Promise<void> {
    await api.patch<MediaFile>(`/media/${encodeURIComponent(id)}`, { name });
    await this.load();
  }

  /** Deletes a file. The server refuses (409 `media_in_use`) while the configuration uses it. */
  async remove(id: string): Promise<MediaDeleted> {
    const done = await api.delete<MediaDeleted>(`/media/${encodeURIComponent(id)}`);
    await this.load();
    return done;
  }
}

export const media = new MediaStore();
