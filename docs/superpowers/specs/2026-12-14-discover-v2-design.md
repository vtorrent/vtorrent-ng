# Catalog v2 and Discover MVP

Date: 2026-12-14
Status: implemented
Scope: `vtorrent-rpc`, `vtorrent-tauri`, `vtorrent-ui`, `vtorrent-torrent`

## Intent

Make the on-chain catalog usable as a discovery surface: searchable listings with
a category, publisher identity, duplicate warnings, and live tracker availability.
This is the first Discover MVP, not the full reputation and metadata product.

## Record

Torrent announcements use the existing `VTRT` OP_RETURN convention:

```
MAGIC(4) | version(1) | type(1) | info_hash(20) | total_size(8 LE) |
category(1) | flags(1) | name_len(1) | name
```

- Version 2 is written by this client. Version 1 records remain readable and
  decode as category `other`.
- The category codes are: 0 other, 1 movies, 2 tv, 3 music, 4 games, 5 software,
  6 books, 7 adult.
- Flags are reserved and must be zero in this version. The decoder ignores them.
- The name is truncated at a UTF-8 boundary to the remaining payload space. A v2
  record leaves 43 bytes for the name.
- The tracker URL remains a second type-tagged OP_RETURN record with version 1.

The publisher is not stored in the payload. The indexer derives it from the
first non-coinbase input's public key and stores the resulting `V…` address. A PQ
input without an ECDSA key leaves the publisher unknown. This is an on-chain
identity, not a signed profile.

## Availability

`GET /api/v1/torrent/catalog/availability?info_hash=…&tracker=…` performs a
best-effort tracker scrape:

- Only HTTP and HTTPS trackers are queried. UDP trackers return unknown.
- `HttpTracker::scrape` reuses the tracker client's URL validation, DNS pinning,
  redirect refusal, and response caps.
- The result is cached for 60 seconds by info hash and tracker.
- Failures return `seeders: null`, `leechers: null`, and a reason. The Discover
  page shows `Peers unknown`.

## UI

`DiscoverPage.tsx` loads the catalog and supports:

- Name and publisher search;
- Category filtering;
- Newest, name, and size sorting;
- Duplicate warnings for matching normalized name and size;
- Publisher filtering by clicking the publisher;
- One-click add and magnet copy;
- Per-listing availability, with the first visible cards queried on mount.

The page is protected by the wallet unlock gate. The server still enforces the
VTR holding policy when a listing is added.

## Tests

- Codec round-trip, UTF-8 truncation, version 1 compatibility, category mapping.
- Publisher derivation from a P2PKH input.
- Catalog indexing with category and publisher fields.
- Scrape response parsing for seeders and leechers.
- Discover listing, availability, duplicate badge, search, and category filter.

## Open

- Signed publisher profiles and subscriptions.
- Tags, descriptions, screenshots, ratings, comments, favorites, and moderation.
- Popular and trending metrics.
- UDP tracker scrape.
- Rich metadata off-chain with an on-chain commitment.
