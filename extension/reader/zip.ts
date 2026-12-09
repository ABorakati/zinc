// SPDX-License-Identifier: MIT OR Apache-2.0
// Clean-room ZIP archive reader with zero external dependencies.
// Supports Stored (method 0) and Deflate (method 8) via native Web
// DecompressionStream("deflate-raw"), with a safe path normalizer that
// rejects directory traversal and absolute paths.

const EOCD_SIGNATURE = 0x06054b50;
const ZIP64_LOCATOR_SIGNATURE = 0x07064b50;
const ZIP64_EOCD_SIGNATURE = 0x06064b50;
const CD_HEADER_SIGNATURE = 0x02014b50;
const LOCAL_HEADER_SIGNATURE = 0x04034b50;
const ZIP64_EXTRA_ID = 0x0001;

const METHOD_STORE = 0;
const METHOD_DEFLATE = 8;

const FLAG_UTF8 = 1 << 11;
const FLAG_ENCRYPTED = 1 << 0;

const MAX_EOCD_COMMENT = 65535;
const EOCD_MIN_SIZE = 22;

export class ZipError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "ZipError";
  }
}

export class ZipPathError extends ZipError {
  constructor(message: string) {
    super(message);
    this.name = "ZipPathError";
  }
}

export interface ZipEntryInfo {
  /** Normalized POSIX-style relative path inside the archive (no leading slash, no `..`). */
  name: string;
  compressedSize: number;
  uncompressedSize: number;
  compressionMethod: number;
  crc32: number;
  isDirectory: boolean;
}

interface InternalZipEntry extends ZipEntryInfo {
  localHeaderOffset: number;
  flags: number;
}

export interface ZipArchive {
  readonly entries: ReadonlyMap<string, ZipEntryInfo>;
  list(): string[];
  has(path: string): boolean;
  readBytes(path: string): Promise<Uint8Array>;
  readText(path: string, encoding?: string): Promise<string>;
}

const CRC32_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let i = 0; i < 256; i++) {
    let c = i;
    for (let k = 0; k < 8; k++) {
      c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    }
    table[i] = c >>> 0;
  }
  return table;
})();

/** Standard IEEE 802.3 CRC-32 checksum. */
export function crc32(data: Uint8Array): number {
  let crc = 0xffffffff;
  for (let i = 0; i < data.length; i++) {
    crc = CRC32_TABLE[(crc ^ data[i]) & 0xff] ^ (crc >>> 8);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

/**
 * Normalizes a ZIP entry path to a clean POSIX relative path.
 * Rejects NUL bytes, Windows drive prefixes, leading slashes, and `..` segments.
 */
export function normalizeZipPath(rawPath: string): string {
  if (typeof rawPath !== "string" || rawPath.length === 0) {
    throw new ZipPathError("ZIP entry path must be a non-empty string");
  }
  if (rawPath.includes("\0")) {
    throw new ZipPathError(`ZIP entry path contains NUL byte: ${JSON.stringify(rawPath)}`);
  }
  const unified = rawPath.replace(/\\/g, "/");
  if (unified.startsWith("/") || /^[a-zA-Z]:/.test(unified)) {
    throw new ZipPathError(`ZIP entry path must be relative: ${rawPath}`);
  }

  const parts = unified.split("/");
  const clean: string[] = [];
  for (const seg of parts) {
    if (seg === "" || seg === ".") {
      continue;
    }
    if (seg === "..") {
      throw new ZipPathError(`ZIP entry path escapes archive root: ${rawPath}`);
    }
    clean.push(seg);
  }

  if (clean.length === 0) {
    throw new ZipPathError(`ZIP entry path resolves to empty path: ${rawPath}`);
  }
  return clean.join("/");
}

/**
 * Resolves a relative reference (e.g. `../images/cover.png`) against a base file path
 * inside a ZIP archive (e.g. `OEBPS/text/ch1.xhtml` -> `OEBPS/images/cover.png`).
 * Rejects references that escape above the archive root or contain NUL/drive prefixes.
 */
export function resolveZipRelativePath(baseFilePath: string, relativeRef: string): string {
  if (typeof relativeRef !== "string" || relativeRef.length === 0) {
    throw new ZipPathError("Relative reference must be non-empty");
  }
  if (relativeRef.includes("\0")) {
    throw new ZipPathError(`Reference contains NUL byte: ${JSON.stringify(relativeRef)}`);
  }

  const unifiedRef = relativeRef.replace(/\\/g, "/");
  if (/^[a-zA-Z]:/.test(unifiedRef)) {
    throw new ZipPathError(`Reference must not contain a drive prefix: ${relativeRef}`);
  }

  const stack: string[] = [];
  if (unifiedRef.startsWith("/")) {
    // Root-relative within the archive (e.g. `/OEBPS/style.css` in some EPUBs)
  } else if (baseFilePath.length > 0) {
    const normalizedBase = normalizeZipPath(baseFilePath);
    const baseParts = normalizedBase.split("/");
    // Drop the filename segment of the base file so we start from its directory.
    baseParts.pop();
    for (const part of baseParts) {
      stack.push(part);
    }
  }

  for (const seg of unifiedRef.split("/")) {
    if (seg === "" || seg === ".") {
      continue;
    }
    if (seg === "..") {
      if (stack.length === 0) {
        throw new ZipPathError(
          `Relative path "${relativeRef}" escapes archive root from "${baseFilePath}"`,
        );
      }
      stack.pop();
      continue;
    }
    stack.push(seg);
  }

  if (stack.length === 0) {
    throw new ZipPathError(
      `Relative path "${relativeRef}" resolves to archive root from "${baseFilePath}"`,
    );
  }
  return stack.join("/");
}

function toUint8Array(input: Uint8Array | ArrayBuffer): Uint8Array {
  if (input instanceof Uint8Array) {
    return input;
  }
  return new Uint8Array(input);
}

function readUint64AsNumber(view: DataView, offset: number): number {
  const lo = view.getUint32(offset, true);
  const hi = view.getUint32(offset + 4, true);
  const value = hi * 0x100000000 + lo;
  if (!Number.isSafeInteger(value)) {
    throw new ZipError("ZIP64 value exceeds safe JavaScript integer range");
  }
  return value;
}

function decodeEntryName(rawBytes: Uint8Array, isUtf8: boolean): string {
  if (isUtf8) {
    return new TextDecoder("utf-8", { fatal: false }).decode(rawBytes);
  }
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(rawBytes);
  } catch {
    let out = "";
    for (let i = 0; i < rawBytes.length; i++) {
      out += String.fromCharCode(rawBytes[i]);
    }
    return out;
  }
}

function findEocdOffset(bytes: Uint8Array, view: DataView): number {
  if (bytes.length < EOCD_MIN_SIZE) {
    throw new ZipError("Data is too small to be a valid ZIP archive");
  }
  const minOffset = Math.max(0, bytes.length - EOCD_MIN_SIZE - MAX_EOCD_COMMENT);
  for (let offset = bytes.length - EOCD_MIN_SIZE; offset >= minOffset; offset--) {
    if (view.getUint32(offset, true) === EOCD_SIGNATURE) {
      const commentLength = view.getUint16(offset + 20, true);
      if (offset + EOCD_MIN_SIZE + commentLength === bytes.length) {
        return offset;
      }
    }
  }
  throw new ZipError("End of Central Directory record not found");
}

interface EocdInfo {
  totalEntries: number;
  cdSize: number;
  cdOffset: number;
}

function parseEocd(bytes: Uint8Array, view: DataView): EocdInfo {
  const eocdOffset = findEocdOffset(bytes, view);
  let totalEntries = view.getUint16(eocdOffset + 10, true);
  let cdSize = view.getUint32(eocdOffset + 12, true);
  let cdOffset = view.getUint32(eocdOffset + 16, true);

  const needsZip64 =
    totalEntries === 0xffff || cdSize === 0xffffffff || cdOffset === 0xffffffff;

  if (needsZip64 && eocdOffset >= 20) {
    const locatorOffset = eocdOffset - 20;
    if (view.getUint32(locatorOffset, true) === ZIP64_LOCATOR_SIGNATURE) {
      const zip64EocdOffset = readUint64AsNumber(view, locatorOffset + 8);
      if (
        zip64EocdOffset + 56 <= bytes.length &&
        view.getUint32(zip64EocdOffset, true) === ZIP64_EOCD_SIGNATURE
      ) {
        if (totalEntries === 0xffff) {
          totalEntries = readUint64AsNumber(view, zip64EocdOffset + 32);
        }
        if (cdSize === 0xffffffff) {
          cdSize = readUint64AsNumber(view, zip64EocdOffset + 40);
        }
        if (cdOffset === 0xffffffff) {
          cdOffset = readUint64AsNumber(view, zip64EocdOffset + 48);
        }
      }
    }
  }

  if (cdOffset + cdSize > bytes.length) {
    throw new ZipError("Central Directory extends past end of ZIP archive");
  }
  return { totalEntries, cdSize, cdOffset };
}

function applyZip64Extra(
  view: DataView,
  extraStart: number,
  extraLength: number,
  current: { uncompressedSize: number; compressedSize: number; localHeaderOffset: number },
): void {
  let pos = extraStart;
  const end = extraStart + extraLength;
  while (pos + 4 <= end) {
    const headerId = view.getUint16(pos, true);
    const dataSize = view.getUint16(pos + 2, true);
    const dataStart = pos + 4;
    if (dataStart + dataSize > end) {
      break;
    }
    if (headerId === ZIP64_EXTRA_ID) {
      let cursor = dataStart;
      if (current.uncompressedSize === 0xffffffff && cursor + 8 <= dataStart + dataSize) {
        current.uncompressedSize = readUint64AsNumber(view, cursor);
        cursor += 8;
      }
      if (current.compressedSize === 0xffffffff && cursor + 8 <= dataStart + dataSize) {
        current.compressedSize = readUint64AsNumber(view, cursor);
        cursor += 8;
      }
      if (current.localHeaderOffset === 0xffffffff && cursor + 8 <= dataStart + dataSize) {
        current.localHeaderOffset = readUint64AsNumber(view, cursor);
      }
      return;
    }
    pos = dataStart + dataSize;
  }
}

async function inflateRaw(compressed: Uint8Array): Promise<Uint8Array> {
  if (typeof DecompressionStream !== "undefined") {
    try {
      const stream = new DecompressionStream("deflate-raw");
      const writer = stream.writable.getWriter();
      const writePromise = writer
        .write(compressed as Uint8Array<ArrayBuffer>)
        .then(() => writer.close());

      const reader = stream.readable.getReader();
      const chunks: Uint8Array[] = [];
      let totalLength = 0;

      while (true) {
        const { value, done } = await reader.read();
        if (done) break;
        if (value) {
          chunks.push(value);
          totalLength += value.byteLength;
        }
      }
      await writePromise;

      const output = new Uint8Array(totalLength);
      let offset = 0;
      for (const chunk of chunks) {
        output.set(chunk, offset);
        offset += chunk.byteLength;
      }
      return output;
    } catch (err) {
      // Fall through to node:zlib only if deflate-raw is unsupported by the runtime.
      if (err instanceof ZipError) throw err;
      const fallback = await tryNodeInflateRaw(compressed);
      if (fallback !== null) {
        return fallback;
      }
      throw new ZipError(
        `Failed to decompress deflate entry: ${err instanceof Error ? err.message : String(err)}`,
      );
    }
  }

  const fallback = await tryNodeInflateRaw(compressed);
  if (fallback !== null) {
    return fallback;
  }
  throw new ZipError("Deflate decompression is unavailable in this environment");
}

async function tryNodeInflateRaw(compressed: Uint8Array): Promise<Uint8Array | null> {
  try {
    // Dynamic non-literal specifier avoids static bundler resolution in browser builds.
    const moduleName = "node:" + "zlib";
    const zlib = (await import(/* @vite-ignore */ moduleName)) as {
      inflateRawSync?: (buf: Uint8Array) => Uint8Array;
    };
    if (typeof zlib.inflateRawSync === "function") {
      const result = zlib.inflateRawSync(compressed);
      return new Uint8Array(result.buffer, result.byteOffset, result.byteLength);
    }
  } catch {
    // Browser environments have no node:zlib; caller reports original error.
  }
  return null;
}

/**
 * Parses a ZIP archive from raw bytes and returns a lazy reader over its entries.
 */
export function readZip(input: Uint8Array | ArrayBuffer): ZipArchive {
  const bytes = toUint8Array(input);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const { totalEntries, cdSize, cdOffset } = parseEocd(bytes, view);

  const internalEntries = new Map<string, InternalZipEntry>();
  const publicEntries = new Map<string, ZipEntryInfo>();

  let pos = cdOffset;
  const cdEnd = cdOffset + cdSize;

  for (let i = 0; i < totalEntries && pos < cdEnd; i++) {
    if (pos + 46 > cdEnd) {
      throw new ZipError("Truncated Central Directory entry");
    }
    const sig = view.getUint32(pos, true);
    if (sig !== CD_HEADER_SIGNATURE) {
      throw new ZipError(`Invalid Central Directory signature at offset ${pos}`);
    }

    const flags = view.getUint16(pos + 8, true);
    const compressionMethod = view.getUint16(pos + 10, true);
    const entryCrc = view.getUint32(pos + 16, true);
    const sizes = {
      compressedSize: view.getUint32(pos + 20, true),
      uncompressedSize: view.getUint32(pos + 24, true),
      localHeaderOffset: view.getUint32(pos + 42, true),
    };
    const nameLength = view.getUint16(pos + 28, true);
    const extraLength = view.getUint16(pos + 30, true);
    const commentLength = view.getUint16(pos + 32, true);

    const nameStart = pos + 46;
    const extraStart = nameStart + nameLength;
    const nextPos = extraStart + extraLength + commentLength;
    if (nextPos > cdEnd) {
      throw new ZipError("Central Directory entry extends past Central Directory bounds");
    }

    if (
      sizes.compressedSize === 0xffffffff ||
      sizes.uncompressedSize === 0xffffffff ||
      sizes.localHeaderOffset === 0xffffffff
    ) {
      applyZip64Extra(view, extraStart, extraLength, sizes);
    }

    const rawName = decodeEntryName(
      bytes.subarray(nameStart, nameStart + nameLength),
      (flags & FLAG_UTF8) !== 0,
    );
    const isDirectory = rawName.endsWith("/") || rawName.endsWith("\\");

    // Reject path traversal or absolute paths on every entry (including directory records).
    const trimmedRaw = isDirectory ? rawName.replace(/[\\/]+$/, "") : rawName;
    if (trimmedRaw.length > 0) {
      const normalized = normalizeZipPath(trimmedRaw);
      const entry: InternalZipEntry = {
        name: normalized,
        compressedSize: sizes.compressedSize,
        uncompressedSize: sizes.uncompressedSize,
        compressionMethod,
        crc32: entryCrc,
        isDirectory,
        localHeaderOffset: sizes.localHeaderOffset,
        flags,
      };
      internalEntries.set(normalized, entry);
      publicEntries.set(normalized, {
        name: entry.name,
        compressedSize: entry.compressedSize,
        uncompressedSize: entry.uncompressedSize,
        compressionMethod: entry.compressionMethod,
        crc32: entry.crc32,
        isDirectory: entry.isDirectory,
      });
    } else if (rawName.includes("..") || rawName.startsWith("/") || rawName.startsWith("\\")) {
      throw new ZipPathError(`Unsafe ZIP entry path: ${rawName}`);
    }

    pos = nextPos;
  }

  async function readBytes(path: string): Promise<Uint8Array> {
    const normalized = normalizeZipPath(path);
    const entry = internalEntries.get(normalized);
    if (!entry) {
      throw new ZipError(`ZIP entry not found: ${normalized}`);
    }
    if (entry.isDirectory) {
      throw new ZipError(`ZIP entry is a directory: ${normalized}`);
    }
    if ((entry.flags & FLAG_ENCRYPTED) !== 0) {
      throw new ZipError(`Encrypted ZIP entries are not supported: ${normalized}`);
    }

    const localOffset = entry.localHeaderOffset;
    if (localOffset + 30 > bytes.length) {
      throw new ZipError(`Local file header out of bounds for ${normalized}`);
    }
    if (view.getUint32(localOffset, true) !== LOCAL_HEADER_SIGNATURE) {
      throw new ZipError(`Invalid local file header signature for ${normalized}`);
    }

    const localNameLength = view.getUint16(localOffset + 26, true);
    const localExtraLength = view.getUint16(localOffset + 28, true);
    const dataStart = localOffset + 30 + localNameLength + localExtraLength;
    const dataEnd = dataStart + entry.compressedSize;
    if (dataEnd > bytes.length) {
      throw new ZipError(`ZIP entry data out of bounds for ${normalized}`);
    }

    const rawSlice = bytes.subarray(dataStart, dataEnd);
    let output: Uint8Array;
    if (entry.compressionMethod === METHOD_STORE) {
      output = rawSlice.slice();
    } else if (entry.compressionMethod === METHOD_DEFLATE) {
      output = await inflateRaw(rawSlice);
    } else {
      throw new ZipError(
        `Unsupported ZIP compression method ${entry.compressionMethod} for ${normalized}`,
      );
    }

    if (entry.uncompressedSize !== output.byteLength) {
      throw new ZipError(
        `Uncompressed size mismatch for ${normalized}: expected ${entry.uncompressedSize}, got ${output.byteLength}`,
      );
    }
    if (entry.crc32 !== 0 && crc32(output) !== entry.crc32) {
      throw new ZipError(`CRC-32 mismatch for ${normalized}`);
    }

    return output;
  }

  return {
    entries: publicEntries,
    list(): string[] {
      return Array.from(publicEntries.keys());
    },
    has(path: string): boolean {
      try {
        return internalEntries.has(normalizeZipPath(path));
      } catch {
        return false;
      }
    },
    readBytes,
    async readText(path: string, encoding = "utf-8"): Promise<string> {
      const data = await readBytes(path);
      return new TextDecoder(encoding, { fatal: false }).decode(data);
    },
  };
}
