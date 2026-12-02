// The media library of the selected server: the files, the limits, and the calls that change them.
// One shared copy, so the picker, the Media page and the bulk form show the same list.

import { api, errorText } from './api';
import type { MediaDeleted, MediaFile, MediaLibrary, MediaRejected, MediaUploaded } from './api-types';

class MediaStore {
  items = $state.raw<MediaFile[]>([]);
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
      this.items = lib.items;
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

  async rename(id: string, name: string): Promise<void> {
    await api.patch<MediaFile>(`/media/${encodeURIComponent(id)}`, { name });
    await this.load();
  }

  /** Deletes a file; `force` is needed while streams use it. */
  async remove(id: string, force: boolean): Promise<MediaDeleted> {
    const done = await api.delete<MediaDeleted>(`/media/${encodeURIComponent(id)}${force ? '?force=true' : ''}`);
    await this.load();
    return done;
  }
}

export const media = new MediaStore();
