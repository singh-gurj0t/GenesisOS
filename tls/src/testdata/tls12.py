# Makes the TLS 1.2 test values in mod.rs, with Python's own HMAC and the
# "cryptography" package (OpenSSL), so ours are checked against another
# implementation:
#
#   python tls\src\testdata\tls12.py
#
# and paste what it prints into mod.rs.

import hashlib
import hmac

from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from cryptography.hazmat.primitives.ciphers.aead import AESGCM, ChaCha20Poly1305


def prf(secret, label, seed, length):
    """TLS 1.2's PRF with SHA-256 (RFC 5246, section 5)."""
    seed = label + seed
    out, a = b"", seed
    while len(out) < length:
        a = hmac.new(secret, a, hashlib.sha256).digest()
        out += hmac.new(secret, a + seed, hashlib.sha256).digest()
    return out[:length]


def show(name, value):
    print(f'pub const {name}: &str = "{value.hex()}";')


# The PRF.
secret = bytes(range(1, 17))
seed = bytes(range(100, 132))
show("PRF_SECRET", secret)
show("PRF_SEED", seed)
show("PRF_OUT", prf(secret, b"test label", seed, 100))

# Key exchange on P-256: our secret, the server's point, our point and the
# shared x coordinate.
ours = ec.derive_private_key(int.from_bytes(bytes(range(40, 72)), "big"), ec.SECP256R1())
theirs = ec.derive_private_key(int.from_bytes(bytes(range(200, 232)), "big"), ec.SECP256R1())


def point(key):
    return key.public_key().public_bytes(Encoding.X962, PublicFormat.UncompressedPoint)


show("ECDH_SECRET", ours.private_numbers().private_value.to_bytes(32, "big"))
show("ECDH_THEIRS", point(theirs))
show("ECDH_OURS", point(ours))
show("ECDH_SHARED", ours.exchange(ec.ECDH(), theirs.public_key()))

# And on P-384.
ours = ec.derive_private_key(int.from_bytes(bytes(range(60, 108)), "big"), ec.SECP384R1())
theirs = ec.derive_private_key(int.from_bytes(bytes(range(150, 198)), "big"), ec.SECP384R1())
show("ECDH384_SECRET", ours.private_numbers().private_value.to_bytes(48, "big"))
show("ECDH384_THEIRS", point(theirs))
show("ECDH384_OURS", point(ours))
show("ECDH384_SHARED", ours.exchange(ec.ECDH(), theirs.public_key()))

# TLS 1.2 records (RFC 5288 and RFC 7905): application data, record number
# 1, as whole records.
message = b"GET / HTTP/1.1\r\n"
sequence = (1).to_bytes(8, "big")
aad = sequence + bytes([23, 3, 3]) + len(message).to_bytes(2, "big")

key, salt = bytes(range(16)), bytes([0xA0, 0xA1, 0xA2, 0xA3])
sealed = sequence + AESGCM(key).encrypt(salt + sequence, message, aad)
show("GCM_KEY", key)
show("GCM_SALT", salt)
show("GCM_RECORD", bytes([23, 3, 3]) + len(sealed).to_bytes(2, "big") + sealed)

key, iv = bytes(range(32, 64)), bytes(range(0xB0, 0xBC))
nonce = bytes(a ^ b for a, b in zip(iv, bytes(4) + sequence))
sealed = ChaCha20Poly1305(key).encrypt(nonce, message, aad)
show("CHACHA_KEY", key)
show("CHACHA_IV", iv)
show("CHACHA_RECORD", bytes([23, 3, 3]) + len(sealed).to_bytes(2, "big") + sealed)
