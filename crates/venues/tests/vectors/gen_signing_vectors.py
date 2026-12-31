"""Independent signing vectors for monte-sui-exec's Ed25519 signer.

Uses only Python's hashlib (BLAKE2b) and the `cryptography` package
(Ed25519), and writes the transaction's BCS by hand from the layout in
sui-sdk-types 0.5.0 (src/transaction/serialization.rs, mod.rs), so the Rust
crates are not consulted for any value.

Seed: RFC 8032 section 7.1 TEST 1 secret key, a published test key. It holds
nothing and must never be funded.

Usage: python3 -I gen_signing_vectors.py <path to rfc8032.txt>
(the RFC text from https://www.rfc-editor.org/rfc/rfc8032.txt). Its output
is what tests/signing_vectors.rs asserts.
"""

import base64
import hashlib
import re
import sys

from cryptography.hazmat.primitives.asymmetric.ed25519 import (
    Ed25519PrivateKey,
    Ed25519PublicKey,
)
from cryptography.hazmat.primitives import serialization


def rfc_test1(path):
    text = open(path).read()
    block = text[text.index("-----TEST 1\n") : text.index("-----TEST 2\n")]

    def field(name, end):
        part = block[block.index(name) + len(name) : block.index(end)]
        return bytes.fromhex(re.sub(r"\s+", "", part.split(":", 1)[1]))

    secret = field("SECRET KEY", "PUBLIC KEY")
    public = field("PUBLIC KEY", "MESSAGE")
    signature = bytes.fromhex(re.sub(r"\s+", "", block[block.index("SIGNATURE:") + 10 :]))
    return secret, public, signature


def blake2b256(data):
    return hashlib.blake2b(data, digest_size=32).digest()


B58 = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"


def base58(data):
    n = int.from_bytes(data, "big")
    out = ""
    while n:
        n, r = divmod(n, 58)
        out = B58[r] + out
    pad = len(data) - len(data.lstrip(b"\0"))
    return "1" * pad + out


def uleb(n):
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def u16(n):
    return n.to_bytes(2, "little")


def u32(n):
    return n.to_bytes(4, "little")


def u64(n):
    return n.to_bytes(8, "little")


def vec(items):
    return uleb(len(items)) + b"".join(items)


def string(s):
    return uleb(len(s)) + s.encode()


def some_u64(n):
    return b"\x01" + u64(n)


NONE = b"\x00"


def address(byte_or_bytes):
    return bytes(byte_or_bytes) if isinstance(byte_or_bytes, (bytes, bytearray)) else bytes([byte_or_bytes] * 32)


def digest_bytes(raw32):
    # A Digest is 32 bytes written as a length-prefixed byte string.
    return uleb(32) + raw32


def transaction(sender, payment, expiration):
    # ProgrammableTransaction: one pure input (u64 7), one MoveCall
    # 0x2::coin::zero() taking Input(0).
    pure = b"\x00" + vec([bytes([b]) for b in u64(7)])  # Input::Pure(Vec<u8>)
    package = bytes(31) + b"\x02"
    move_call = (
        b"\x00"  # Command::MoveCall
        + package
        + string("coin")
        + string("zero")
        + vec([])  # type arguments
        + vec([b"\x01" + u16(0)])  # Argument::Input(0)
    )
    kind = b"\x00" + vec([pure]) + vec([move_call])  # ProgrammableTransaction
    gas = payment + sender + u64(100) + u64(25_000_000)  # objects, owner, price, budget
    return b"\x00" + kind + sender + gas + expiration  # TransactionData::V1


def main():
    secret, rfc_public, rfc_signature = rfc_test1(sys.argv[1])
    key = Ed25519PrivateKey.from_private_bytes(secret)
    public = key.public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw
    )
    # The RFC's own vector, checked by computation.
    assert public == rfc_public, "RFC public key"
    assert key.sign(b"") == rfc_signature, "RFC signature over the empty message"
    Ed25519PublicKey.from_public_bytes(public).verify(rfc_signature, b"")
    print("rfc8032 test 1: public key and signature reproduced")

    sender = blake2b256(b"\x00" + public)  # Ed25519 flag 0x00, then the key
    print(f"seed={secret.hex()}")
    print(f"public_key={public.hex()}")
    print(f"address=0x{sender.hex()}")

    cases = {
        "address_balance": (
            vec([]),
            b"\x02"  # TransactionExpiration::ValidDuring
            + some_u64(1337)
            + some_u64(1337)
            + NONE
            + NONE
            + digest_bytes(bytes([9] * 32))
            + u32(5),
        ),
        "coins": (
            vec([address(7) + u64(12) + digest_bytes(bytes([8] * 32))]),
            b"\x01" + u64(1337),  # TransactionExpiration::Epoch
        ),
    }
    for name, (payment, expiration) in cases.items():
        bcs = transaction(sender, payment, expiration)
        tx_digest = blake2b256(b"TransactionData::" + bcs)
        signing = blake2b256(b"\x00\x00\x00" + bcs)  # intent: TransactionData, V0, Sui
        signature = key.sign(signing)
        Ed25519PublicKey.from_public_bytes(public).verify(signature, signing)
        user_signature = b"\x00" + signature + public
        print(f"[{name}]")
        print(f"bcs={bcs.hex()}")
        print(f"digest={base58(tx_digest)}")
        print(f"signing_digest={signing.hex()}")
        print(f"signature={signature.hex()}")
        print(f"user_signature_base64={base64.b64encode(user_signature).decode()}")


main()
