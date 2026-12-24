export interface PinnedAsset {
  readonly url: string;
  readonly sha256: string;
  readonly byteLength: number;
}

export type MachineAsset = Blob | PinnedAsset;

export interface CoreMachineAssets {
  readonly module: MachineAsset;
  readonly disk: {
    readonly size: number;
    readonly chunkBytes: number;
    readonly compression: 'raw' | 'lz4' | 'deflate';
    readonly chunks: ReadonlyMap<number, MachineAsset>;
  };
}

export type BootSource =
  | {
      kind: 'cold';
      kernel: MachineAsset;
      initrd: MachineAsset;
      initrdGzip: boolean;
      arguments: string;
      memoryMiB: number;
      entropy?: 'linux' | 'darwin-xnu';
    }
  | { kind: 'bootSnapshot'; state: MachineAsset }
  | { kind: 'checkpoint'; state: Blob };

export interface MachineOptions {
  metal?: { sharedMemoryMiB?: number };
  network?: {
    mirror?: ReadonlyMap<string, MachineAsset>;
    relay?: { url: string; destinations: readonly { host: string; port: number }[] };
  };
  signal?: AbortSignal;
  onConsole?: (output: Uint8Array) => void | Promise<void>;
}

export type MachineExit =
  | { kind: 'closed' }
  | { kind: 'error'; error: unknown }
  | { kind: 'halted'; reason: number; programCounter: bigint; instructions: bigint; instruction?: number };

export class BrowserMachine {
  private constructor();
  static open(assets: CoreMachineAssets, boot: BootSource, options?: MachineOptions): Promise<BrowserMachine>;
  readonly closed: Promise<MachineExit>;
  write(input: string | Uint8Array): void;
  checkpoint(): Promise<Blob>;
  fork(options?: MachineOptions): Promise<BrowserMachine>;
  close(): void;
}
