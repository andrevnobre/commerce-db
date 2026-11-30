/**
 * A point in a store's history, from an acknowledgement or a read. Pass it
 * as `atLeast` for a read that must see everything up to it, or keep its
 * `bytes` to hand to another process. The empty version is "no
 * requirement".
 */
export class Version {
  readonly bytes: Uint8Array;

  constructor(bytes: Uint8Array = new Uint8Array()) {
    this.bytes = bytes;
  }

  /** The empty version. */
  static readonly none: Version = new Version();

  get isZero(): boolean {
    return this.bytes.length === 0;
  }

  /**
   * Whether this version is newer than `other`.
   *
   * The protocol treats versions as opaque, and other clients must. This
   * SDK ships with the server and is versioned with it, so it may read the
   * token — a protobuf message whose field 1 is a sequence number — to keep
   * the newest of several: acknowledgements of concurrent writes can
   * arrive out of order. A token it cannot read counts as no version.
   */
  isAfter(other: Version): boolean {
    return sequence(this.bytes) > sequence(other.bytes);
  }

  /**
   * The version for people to read — in logs, on a page — such as `v1042`.
   * Not for parsing: what a version holds may change.
   */
  toString(): string {
    return this.isZero ? "v0" : `v${sequence(this.bytes)}`;
  }

  /** The newer of two versions. */
  static newest(a: Version, b: Version): Version {
    return b.isAfter(a) ? b : a;
  }
}

function sequence(token: Uint8Array): bigint {
  let at = 0;
  const varint = (): bigint | undefined => {
    let value = 0n;
    for (let shift = 0n; shift < 70n; shift += 7n) {
      const byte = token[at++];
      if (byte === undefined) return undefined;
      value |= BigInt(byte & 0x7f) << shift;
      if ((byte & 0x80) === 0) return value;
    }
    return undefined;
  };
  while (at < token.length) {
    const tag = varint();
    if (tag === undefined) return 0n;
    const field = tag >> 3n;
    const wire = Number(tag & 7n);
    if (field === 1n && wire === 0) return varint() ?? 0n;
    if (wire === 0) {
      if (varint() === undefined) return 0n;
    } else if (wire === 2) {
      const length = varint();
      if (length === undefined) return 0n;
      at += Number(length);
    } else if (wire === 1) {
      at += 8;
    } else if (wire === 5) {
      at += 4;
    } else {
      return 0n;
    }
  }
  return 0n;
}
