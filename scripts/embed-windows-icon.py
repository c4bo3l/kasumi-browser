#!/usr/bin/env python3
"""Replace the icon group in a Windows PE executable (CEF bootstrap.exe).

CEF 158's bootstrap executable embeds a default icon (RT_GROUP_ICON ID 32512).
Kasumi stages that bootstrap as kasumi-browser.exe, so without this step the
installed executable, shortcuts, window, and taskbar show the wrong icon.

This script is intentionally dependency-free and works on every host (unlike
CEF's embed_resource.py, whose editing path uses Win32 APIs and only runs on
Windows). It rebuilds only the existing `.rsrc` section, preserving every
unrelated resource and keeping the section's original file offset/size. If the
replacement resources do not fit into the existing resource section, it fails
closed instead of producing a corrupt executable.
"""

import argparse
import os
import struct
import sys
import tempfile
import zlib

RT_ICON = 3
RT_GROUP_ICON = 14
BOOTSTRAP_ICON_GROUP_ID = 32512
# Windows' title-bar/taskbar/Explorer icon loaders need classic DIB RT_ICON
# payloads for small sizes; keeping the embedded set at <=48 px keeps the
# rebuilt .rsrc section within the existing bootstrap resource section.
DEFAULT_MAX_ICON_SIZE = 48
PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"


class PatchError(Exception):
    pass


def align(value, alignment):
    return (value + alignment - 1) & ~(alignment - 1)


def parse_ico(data):
    if len(data) < 6:
        raise PatchError("ICO header is truncated")
    reserved, kind, count = struct.unpack_from("<HHH", data, 0)
    end = 6 + count * 16
    if reserved != 0 or kind != 1 or count == 0 or end > len(data):
        raise PatchError("invalid ICO directory")
    images = []
    for index in range(count):
        entry = 6 + index * 16
        metadata = data[entry : entry + 8]
        length, offset = struct.unpack_from("<II", data, entry + 8)
        if metadata[3] != 0 or length == 0 or offset < end or offset + length > len(data):
            raise PatchError(f"invalid ICO image {index}")
        width = metadata[0] or 256
        height = metadata[1] or 256
        images.append((width, height, metadata, data[offset : offset + length]))
    return images


def decode_png_rgba(data):
    """Decode a non-interlaced 8-bit PNG into top-down RGBA pixels."""
    if not data.startswith(PNG_SIGNATURE):
        raise PatchError("image payload is not PNG")
    pos = len(PNG_SIGNATURE)
    width = height = color_type = bit_depth = interlace = None
    idat = bytearray()
    while pos + 8 <= len(data):
        length, chunk_type = struct.unpack_from(">I4s", data, pos)
        pos += 8
        if pos + length + 4 > len(data):
            raise PatchError("truncated PNG chunk")
        chunk = data[pos : pos + length]
        pos += length + 4
        if chunk_type == b"IHDR":
            width, height, bit_depth, color_type, compression, filter_method, interlace = (
                struct.unpack(">IIBBBBB", chunk)
            )
            if compression != 0 or filter_method != 0 or interlace != 0:
                raise PatchError("unsupported PNG compression/filter/interlace")
        elif chunk_type == b"IDAT":
            idat.extend(chunk)
        elif chunk_type == b"IEND":
            break
    if not width or not height or bit_depth != 8 or color_type not in (0, 2, 4, 6):
        raise PatchError("unsupported PNG format")
    channels = {0: 1, 2: 3, 4: 2, 6: 4}[color_type]
    stride = width * channels
    try:
        raw = zlib.decompress(bytes(idat))
    except zlib.error as error:
        raise PatchError(f"invalid PNG data: {error}")
    expected = (stride + 1) * height
    if len(raw) < expected:
        raise PatchError("truncated PNG scanlines")
    rgba = bytearray(width * height * 4)
    previous = bytearray(stride)
    cursor = 0
    for y in range(height):
        filter_type = raw[cursor]
        cursor += 1
        scan = bytearray(raw[cursor : cursor + stride])
        cursor += stride
        for i in range(stride):
            left = scan[i - channels] if i >= channels else 0
            up = previous[i]
            up_left = previous[i - channels] if i >= channels else 0
            if filter_type == 1:
                scan[i] = (scan[i] + left) & 0xFF
            elif filter_type == 2:
                scan[i] = (scan[i] + up) & 0xFF
            elif filter_type == 3:
                scan[i] = (scan[i] + ((left + up) // 2)) & 0xFF
            elif filter_type == 4:
                p = left + up - up_left
                pa = abs(p - left)
                pb = abs(p - up)
                pc = abs(p - up_left)
                predictor = left if (pa <= pb and pa <= pc) else (up if pb <= pc else up_left)
                scan[i] = (scan[i] + predictor) & 0xFF
            elif filter_type != 0:
                raise PatchError(f"unsupported PNG filter {filter_type}")
        dst = y * width * 4
        for x in range(width):
            src = x * channels
            out = dst + x * 4
            if color_type == 6:
                rgba[out : out + 4] = scan[src : src + 4]
            elif color_type == 2:
                rgba[out : out + 4] = bytes(
                    (scan[src], scan[src + 1], scan[src + 2], 0xFF)
                )
            elif color_type == 4:
                gray, alpha = scan[src], scan[src + 1]
                rgba[out : out + 4] = bytes((gray, gray, gray, alpha))
            else:
                gray = scan[src]
                rgba[out : out + 4] = bytes((gray, gray, gray, 0xFF))
        previous = scan
    return width, height, rgba


def rgba_to_icon_dib(width, height, rgba):
    """Build a classic 32bpp bottom-up RT_ICON DIB with an AND mask."""
    pixels = bytearray(width * height * 4)
    mask_stride = ((width + 31) // 32) * 4
    mask = bytearray(mask_stride * height)
    for y in range(height):
        src_y = height - 1 - y
        for x in range(width):
            src = (src_y * width + x) * 4
            dst = (y * width + x) * 4
            r, g, b, a = rgba[src : src + 4]
            pixels[dst : dst + 4] = bytes((b, g, r, a))
            if a == 0:
                mask[y * mask_stride + x // 8] |= 0x80 >> (x % 8)
    header = struct.pack(
        "<IiiHHIIiiII",
        40,
        width,
        height * 2,
        1,
        32,
        0,
        len(pixels) + len(mask),
        0,
        0,
        0,
        0,
    )
    return header + bytes(pixels) + bytes(mask)


def ico_image_to_dib(width, height, payload):
    if payload.startswith(PNG_SIGNATURE):
        decoded_width, decoded_height, rgba = decode_png_rgba(payload)
        if (decoded_width, decoded_height) != (width, height):
            raise PatchError("ICO metadata and PNG dimensions disagree")
        return rgba_to_icon_dib(width, height, rgba)
    raise PatchError("only PNG-backed ICO entries are supported for icon embedding")


def parse_pe(data):
    if len(data) < 0x40 or data[:2] != b"MZ":
        raise PatchError("target is not a PE executable (missing MZ)")
    pe_offset = struct.unpack_from("<I", data, 0x3C)[0]
    if data[pe_offset : pe_offset + 4] != b"PE\0\0":
        raise PatchError("target is not a PE executable (missing PE signature)")
    coff = pe_offset + 4
    _, section_count, _, _, _, optional_size, _ = struct.unpack_from(
        "<HHIIIHH", data, coff
    )
    optional = coff + 20
    magic = struct.unpack_from("<H", data, optional)[0]
    if magic == 0x20B:  # PE32+
        directory_offset = optional + 112
    elif magic == 0x10B:  # PE32
        directory_offset = optional + 96
    else:
        raise PatchError(f"unsupported PE optional header magic 0x{magic:x}")
    resource_dir = directory_offset + 2 * 8
    rsrc_rva, rsrc_size = struct.unpack_from("<II", data, resource_dir)
    if rsrc_rva == 0 or rsrc_size == 0:
        raise PatchError("target has no resource directory")

    section_table = optional + optional_size
    sections = []
    rsrc_section = None
    for index in range(section_count):
        offset = section_table + index * 40
        name = data[offset : offset + 8].rstrip(b"\0").decode("ascii", "replace")
        virtual_size, virtual_address, raw_size, raw_offset = struct.unpack_from(
            "<IIII", data, offset + 8
        )
        section = {
            "index": index,
            "name": name,
            "header": offset,
            "virtual_size": virtual_size,
            "virtual_address": virtual_address,
            "raw_size": raw_size,
            "raw_offset": raw_offset,
        }
        sections.append(section)
        if virtual_address <= rsrc_rva < virtual_address + max(virtual_size, raw_size):
            rsrc_section = section
    if rsrc_section is None:
        raise PatchError("resource directory is not backed by a section")
    if not (
        rsrc_section["raw_offset"]
        <= rsrc_section["raw_offset"] + rsrc_section["raw_size"]
        <= len(data)
    ):
        raise PatchError("resource section extends past end of file")
    return {
        "resource_directory_entry": resource_dir,
        "resource_rva": rsrc_rva,
        "resource_size": rsrc_size,
        "section": rsrc_section,
        "sections": sections,
    }


def rva_to_file_offset(pe, data, rva):
    for section in pe["sections"]:
        start = section["virtual_address"]
        end = start + max(section["virtual_size"], section["raw_size"])
        if start <= rva < end:
            offset = section["raw_offset"] + (rva - start)
            if offset > len(data):
                raise PatchError("resource RVA points past end of file")
            return offset
    raise PatchError(f"resource RVA 0x{rva:x} is not mapped")


def read_resource_name(data, base, relative_offset):
    pos = base + relative_offset
    if pos + 2 > len(data):
        raise PatchError("resource name extends past end of file")
    length = struct.unpack_from("<H", data, pos)[0]
    end = pos + 2 + length * 2
    if end > len(data):
        raise PatchError("resource name extends past end of file")
    return data[pos + 2 : end].decode("utf-16le")


def parse_resources(data, pe):
    section = pe["section"]
    base = section["raw_offset"]
    limit = base + section["raw_size"]

    def walk(directory_offset, path, resources):
        pos = base + directory_offset
        if pos + 16 > limit:
            raise PatchError("resource directory extends past section")
        _, _, _, _, named_count, id_count = struct.unpack_from(
            "<IIHHHH", data, pos
        )
        count = named_count + id_count
        if pos + 16 + count * 8 > limit:
            raise PatchError("resource directory entries extend past section")
        for index in range(count):
            entry = pos + 16 + index * 8
            name_field, child_field = struct.unpack_from("<II", data, entry)
            if name_field & 0x80000000:
                key = read_resource_name(data, base, name_field & 0x7FFFFFFF)
            else:
                key = name_field
            child_path = path + (key,)
            if child_field & 0x80000000:
                walk(child_field & 0x7FFFFFFF, child_path, resources)
            else:
                data_entry = base + child_field
                if data_entry + 16 > limit:
                    raise PatchError("resource data entry extends past section")
                data_rva, size, codepage, reserved = struct.unpack_from(
                    "<IIII", data, data_entry
                )
                data_offset = rva_to_file_offset(pe, data, data_rva)
                if data_offset + size > len(data):
                    raise PatchError("resource payload extends past end of file")
                resources[child_path] = (
                    data[data_offset : data_offset + size],
                    codepage,
                    reserved,
                )

    resources = {}
    walk(0, (), resources)
    return resources


def icon_group_entries(payload):
    if len(payload) < 6:
        raise PatchError("icon group resource is truncated")
    reserved, kind, count = struct.unpack_from("<HHH", payload, 0)
    if reserved != 0 or kind != 1 or len(payload) != 6 + count * 14:
        raise PatchError("invalid icon group resource")
    return [
        struct.unpack_from("<H", payload, 6 + index * 14 + 12)[0]
        for index in range(count)
    ]


def resource_sort_key(item):
    key = item[0]
    if isinstance(key, str):
        return (0, key.casefold(), key)
    return (1, key, "")


class DirNode:
    def __init__(self, path):
        self.path = path
        self.offset = 0
        self.entries = []  # (key, DirNode | DataRef)


class DataRef:
    def __init__(self, payload, codepage, reserved):
        self.payload = payload
        self.codepage = codepage
        self.reserved = reserved
        self.offset = 0
        self.blob_offset = 0


def build_tree(resources):
    root = DirNode(())

    def insert(node, path, full_key):
        if not path:
            raise PatchError("empty resource path")
        key = path[0]
        if len(path) == 1:
            payload, codepage, reserved = resources[full_key]
            node.entries.append((key, DataRef(payload, codepage, reserved)))
            return
        child = None
        for existing_key, existing in node.entries:
            if existing_key == key and isinstance(existing, DirNode):
                child = existing
                break
        if child is None:
            child = DirNode(node.path + (key,))
            node.entries.append((key, child))
        insert(child, path[1:], full_key)

    for path in resources:
        insert(root, path, path)
    for node in walk_nodes(root):
        node.entries.sort(key=resource_sort_key)
    return root


def walk_nodes(node):
    yield node
    for _, value in node.entries:
        if isinstance(value, DirNode):
            yield from walk_nodes(value)


def serialize_resources(root, resource_rva, original_raw_size):
    directories = list(walk_nodes(root))
    cursor = 0
    for node in directories:
        node.offset = cursor
        cursor += 16 + 8 * len(node.entries)

    data_refs = []
    for node in directories:
        for _, value in node.entries:
            if isinstance(value, DataRef):
                value.offset = cursor
                cursor += 16
                data_refs.append(value)

    string_offsets = {}
    for node in directories:
        for key, _ in node.entries:
            if isinstance(key, str) and key not in string_offsets:
                string_offsets[key] = cursor
                cursor += 2 + len(key.encode("utf-16le"))
    if cursor % 4:
        cursor = align(cursor, 4)

    cursor = align(cursor, 8)
    for ref in data_refs:
        ref.blob_offset = cursor
        cursor += len(ref.payload)
        if cursor % 8:
            cursor = align(cursor, 8)

    if cursor > original_raw_size:
        raise PatchError(
            f"replacement resources need {cursor} bytes but .rsrc only has "
            f"{original_raw_size} bytes"
        )

    output = bytearray(original_raw_size)
    for node in directories:
        named = [(key, value) for key, value in node.entries if isinstance(key, str)]
        ids = [(key, value) for key, value in node.entries if not isinstance(key, str)]
        struct.pack_into(
            "<IIHHHH",
            output,
            node.offset,
            0,
            0,
            0,
            0,
            len(named),
            len(ids),
        )
        for index, (key, value) in enumerate(named + ids):
            entry_offset = node.offset + 16 + index * 8
            if isinstance(key, str):
                name_field = 0x80000000 | string_offsets[key]
            else:
                name_field = key
            if isinstance(value, DataRef):
                child_field = value.offset
            else:
                child_field = 0x80000000 | value.offset
            struct.pack_into("<II", output, entry_offset, name_field, child_field)

    for key, offset in string_offsets.items():
        encoded = key.encode("utf-16le")
        struct.pack_into("<H", output, offset, len(encoded) // 2)
        output[offset + 2 : offset + 2 + len(encoded)] = encoded

    for ref in data_refs:
        struct.pack_into(
            "<IIII",
            output,
            ref.offset,
            resource_rva + ref.blob_offset,
            len(ref.payload),
            ref.codepage,
            ref.reserved,
        )
        output[ref.blob_offset : ref.blob_offset + len(ref.payload)] = ref.payload

    return bytes(output[:cursor])


def replace_bootstrap_icon(file_data, ico_data, max_icon_size):
    pe = parse_pe(file_data)
    resources = parse_resources(file_data, pe)

    images = parse_ico(ico_data)
    selected = [image for image in images if max(image[0], image[1]) <= max_icon_size]
    if not selected:
        raise PatchError(f"ICO has no images at or below {max_icon_size}px")
    selected = [
        (
            width,
            height,
            bytes(
                (
                    width if width < 256 else 0,
                    height if height < 256 else 0,
                    0,
                    0,
                )
            )
            + struct.pack("<HH", 1, 32),
            ico_image_to_dib(width, height, payload),
        )
        for width, height, _, payload in selected
    ]
    selected.sort(key=lambda image: (image[0], image[1]))

    group_key = (RT_GROUP_ICON, BOOTSTRAP_ICON_GROUP_ID)
    group_languages = sorted(
        key[2] for key in resources if key[:2] == group_key
    )
    if not group_languages:
        raise PatchError(
            f"bootstrap icon group {BOOTSTRAP_ICON_GROUP_ID} does not exist"
        )

    retained_groups = {
        path: payload
        for path, (payload, _, _) in resources.items()
        if path[0] == RT_GROUP_ICON and path[:2] != group_key
    }
    retained_icon_ids = {
        image_id
        for payload in retained_groups.values()
        for image_id in icon_group_entries(payload)
    }
    old_icon_ids = set()
    for language in group_languages:
        payload = resources[(RT_GROUP_ICON, BOOTSTRAP_ICON_GROUP_ID, language)][0]
        old_icon_ids.update(icon_group_entries(payload))
    for key in list(resources):
        if key[0] == RT_ICON and key[1] in old_icon_ids - retained_icon_ids:
            del resources[key]
    for language in group_languages:
        del resources[(RT_GROUP_ICON, BOOTSTRAP_ICON_GROUP_ID, language)]

    used_icon_ids = {
        key[1] for key in resources if key[0] == RT_ICON and isinstance(key[1], int)
    } | retained_icon_ids
    next_id = 1
    allocated = []
    for _ in selected:
        while next_id in used_icon_ids:
            next_id += 1
        if next_id > 0xFFFF:
            raise PatchError("no free icon resource IDs")
        allocated.append(next_id)
        used_icon_ids.add(next_id)
        next_id += 1

    group_payload = struct.pack("<HHH", 0, 1, len(selected))
    for (width, height, metadata, payload), image_id in zip(selected, allocated):
        group_payload += metadata + struct.pack("<IH", len(payload), image_id)

    for language in group_languages:
        resources[(RT_GROUP_ICON, BOOTSTRAP_ICON_GROUP_ID, language)] = (
            group_payload,
            0,
            0,
        )
        for (_, _, _, payload), image_id in zip(selected, allocated):
            resources[(RT_ICON, image_id, language)] = (payload, 0, 0)

    root = build_tree(resources)
    section = pe["section"]
    new_section = serialize_resources(
        root, pe["resource_rva"], section["raw_size"]
    )

    result = bytearray(file_data)
    start = section["raw_offset"]
    end = start + section["raw_size"]
    result[start:end] = b"\0" * section["raw_size"]
    result[start : start + len(new_section)] = new_section
    # Keep the resource directory size covering the rebuilt section payload.
    struct.pack_into(
        "<I", result, pe["resource_directory_entry"] + 4, align(len(new_section), 8)
    )
    verify_patched_icon(bytes(result), selected, group_key)
    return bytes(result)


def verify_patched_icon(file_data, expected_images, group_key):
    pe = parse_pe(file_data)
    resources = parse_resources(file_data, pe)
    groups = [key for key in resources if key[:2] == group_key]
    if not groups:
        raise PatchError("patched executable is missing the icon group")
    for group in groups:
        payload = resources[group][0]
        image_ids = icon_group_entries(payload)
        if len(image_ids) != len(expected_images):
            raise PatchError("patched icon group image count mismatch")
        for index, (image_id, (width, height, metadata, payload_bytes)) in enumerate(
            zip(image_ids, expected_images)
        ):
            actual = resources.get((RT_ICON, image_id, group[2]))
            if actual is None or actual[0] != payload_bytes:
                raise PatchError("patched icon image payload mismatch")
            entry_metadata, entry_length, entry_id = struct.unpack_from(
                "<8sIH", payload, 6 + index * 14
            )
            if (
                entry_metadata != metadata
                or entry_length != len(payload_bytes)
                or entry_id != image_id
            ):
                raise PatchError("patched icon group metadata mismatch")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", required=True, help="Windows PE executable to patch")
    parser.add_argument("--icon", required=True, help="ICO file with Kasumi icon images")
    parser.add_argument(
        "--max-size",
        type=int,
        default=DEFAULT_MAX_ICON_SIZE,
        help="largest ICO image dimension to embed as DIB (default: 48; keeps .rsrc in place)",
    )
    args = parser.parse_args(argv)
    if not 1 <= args.max_size <= 256:
        parser.error("--max-size must be between 1 and 256")
    target = os.path.abspath(args.target)
    try:
        with open(target, "rb") as handle:
            original = handle.read()
        with open(args.icon, "rb") as handle:
            ico = handle.read()
        patched = replace_bootstrap_icon(original, ico, args.max_size)
        if patched == original:
            return 0
        directory = os.path.dirname(target)
        descriptor, temporary = tempfile.mkstemp(
            prefix=".kasumi-icon-", suffix=".tmp", dir=directory
        )
        try:
            with os.fdopen(descriptor, "wb") as handle:
                handle.write(patched)
            os.replace(temporary, target)
        finally:
            if os.path.exists(temporary):
                os.unlink(temporary)
    except (OSError, PatchError) as error:
        print(f"error: could not embed Windows icon into {target}: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
