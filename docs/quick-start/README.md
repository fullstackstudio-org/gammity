# Quick start

Everything you need to go from an empty Linux server to a restream that carries real traffic. Read the pages in
this order; each one stands on its own, so you can also jump to the one you need.

1. [Install gammity](install.md): requirements, the installer, a verified manual install, the first start and the
   first login.
2. [The dashboard](dashboard.md): where things are, and how every change is reviewed before it is saved.
3. [Your first stream](first-stream.md): a UDP multicast in, HLS and HTTP-TS out, from the dashboard and from the
   JSON file.
4. [Media addresses](addresses.md): how inputs and outputs are written, with one example of each kind.
5. [Transcode a channel](transcode.md): convert a stream you have to H.264 and AAC, with an adaptive ladder, and keep
   its id and play addresses.
6. [Update gammity](update.md): from the dashboard, from the command line, and how to go back.
7. [Manage the service](service.md): start, stop, reload or restart, and where the logs are.
8. [Backup and restore](backup.md): what to copy, config history and the DVR archive.
9. [Hardware requirements](hardware.md): CPU, memory and network for the number of streams you plan, DVB cards and
   GPUs.
10. [System tune](tune.md): a script that sets the kernel and network settings a restreamer wants, and takes them
   back out again.

Coming from Cesbo Astra? Do the install and first stream here, then read [Migrating from Cesbo
Astra](../astra-migration.md) and [Importing an Astra config](../import.md).

> [!NOTE]
> Every command on these pages that changes the host starts with `sudo`. In shell blocks the `$ ` in front of a
> command is the prompt: do not type it. Addresses such as `239.255.0.1` and `203.0.113.5` are examples from the
> ranges reserved for documentation and private use; replace them with your own.
