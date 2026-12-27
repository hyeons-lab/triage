import 'dart:math' show max, min;

import 'package:flutter/foundation.dart';
import 'package:triage_client/terminal/terminal_cell_buffer.dart';
import 'package:triage_client/terminal/terminal_cell_protocol.dart';
import 'package:triage_client/terminal/terminal_selection.dart';

const int _kMaxWrappedRowSpan = 32;

/// Half-open column span `[startCol, endCol)` on a single [virtualRow] covered
/// by a detected [TerminalLink].
@immutable
class TerminalLinkSegment {
  const TerminalLinkSegment({
    required this.virtualRow,
    required this.startCol,
    required this.endCol,
  });

  final int virtualRow;
  final int startCol;
  final int endCol;

  bool containsCol(int col) => col >= startCol && col < endCol;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      (other is TerminalLinkSegment &&
          other.virtualRow == virtualRow &&
          other.startCol == startCol &&
          other.endCol == endCol);

  @override
  int get hashCode => Object.hash(virtualRow, startCol, endCol);

  @override
  String toString() =>
      'TerminalLinkSegment(row: $virtualRow, cols: [$startCol, $endCol))';
}

/// A clickable `http://` or `https://` URL detected across one or more
/// logical terminal rows.
@immutable
class TerminalLink {
  const TerminalLink({
    required this.url,
    required this.uri,
    required this.segments,
  });

  final String url;
  final Uri uri;
  final List<TerminalLinkSegment> segments;

  bool containsCell(CellOffset cell) {
    for (final seg in segments) {
      if (seg.virtualRow == cell.y && seg.containsCol(cell.x)) {
        return true;
      }
    }
    return false;
  }

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      (other is TerminalLink &&
          other.url == url &&
          listEquals(other.segments, segments));

  @override
  int get hashCode => Object.hash(url, Object.hashAll(segments));

  @override
  String toString() => 'TerminalLink($url, segments: $segments)';
}

final RegExp _schemePattern = RegExp(r'https?://', caseSensitive: false);

bool _isExcludedUrlCodeUnit(int cu) {
  if (cu <= 0x20 || cu == 0x7F) return true;
  if (cu >= 0x2500 && cu <= 0x259F) return true;
  switch (cu) {
    case 0x22: // "
    case 0x27: // '
    case 0x3C: // <
    case 0x3E: // >
    case 0x5C: // \
    case 0x5E: // ^
    case 0x60: // `
    case 0x7B: // {
    case 0x7C: // |
    case 0x7D: // }
      return true;
    default:
      // Catch non-ASCII whitespace such as NBSP or Unicode line/space separators.
      return cu > 0x7F && String.fromCharCode(cu).trim().isEmpty;
  }
}

/// Detects all clickable `http://` and `https://` URLs whose logical lines
/// intersect `[firstRow, lastRowExclusive)` in [buffer].
///
/// Soft-wrapped rows (`wrapsNext == true`) are joined across row boundaries so
/// wrapped URLs are returned as a single [TerminalLink] with per-row segments.
List<TerminalLink> detectLinksInRowRange(
  TerminalCellBuffer buffer,
  int firstRow,
  int lastRowExclusive,
) {
  final total = buffer.totalLines;
  if (total <= 0 || buffer.viewWidth <= 0) {
    return const <TerminalLink>[];
  }
  final start = firstRow.clamp(0, total);
  final end = lastRowExclusive.clamp(start, total);
  if (start >= end) {
    return const <TerminalLink>[];
  }

  final links = <TerminalLink>[];
  var row = start;
  int? prevLogicalEnd;
  while (row < end) {
    if (buffer.lineAtVirtualRow(row) == null) {
      row += 1;
      continue;
    }

    var logicalStart = row;
    while (logicalStart > 0 && (row - logicalStart) < _kMaxWrappedRowSpan) {
      final prev = buffer.lineAtVirtualRow(logicalStart - 1);
      if (prev == null || !prev.wrapsNext) {
        break;
      }
      logicalStart -= 1;
    }

    final forwardAnchor = max(row, end - 1);
    var logicalEnd = row;
    while (logicalEnd + 1 < total &&
        (logicalEnd < forwardAnchor ||
            (logicalEnd - forwardAnchor) < _kMaxWrappedRowSpan)) {
      final cur = buffer.lineAtVirtualRow(logicalEnd);
      if (cur == null || !cur.wrapsNext) {
        break;
      }
      if (buffer.lineAtVirtualRow(logicalEnd + 1) == null) {
        break;
      }
      logicalEnd += 1;
    }

    _extractLinksFromLogicalLine(
      buffer,
      logicalStart,
      logicalEnd,
      links,
      minLastSegmentRow: prevLogicalEnd == null ? null : prevLogicalEnd + 1,
    );
    prevLogicalEnd = logicalEnd;
    row = logicalEnd + 1;
  }

  return links;
}

/// Returns the [TerminalLink] at [cell] in [buffer], or `null` if none covers
/// that cell.
TerminalLink? detectLinkAtCell(TerminalCellBuffer buffer, CellOffset cell) {
  if (cell.y < 0 || cell.y >= buffer.totalLines) {
    return null;
  }
  if (cell.x < 0 || cell.x >= buffer.viewWidth) {
    return null;
  }
  final links = detectLinksInRowRange(buffer, cell.y, cell.y + 1);
  for (final link in links) {
    if (link.containsCell(cell)) {
      return link;
    }
  }
  return null;
}

void _extractLinksFromLogicalLine(
  TerminalCellBuffer buffer,
  int logicalStart,
  int logicalEnd,
  List<TerminalLink> out, {
  int? minLastSegmentRow,
}) {
  // Fast pre-check: avoid allocating buffers when no row contains `:`.
  var mightHaveUrl = false;
  for (var r = logicalStart; r <= logicalEnd; r++) {
    final line = buffer.lineAtVirtualRow(r);
    if (line == null) continue;
    final maxCols = line.storedCols;
    for (var c = 0; c < maxCols; c++) {
      if ((line.getAttrs(c) & kAttrInvisible) == 0 &&
          line.getCodePoint(c) == 0x3A /* ':' */ ) {
        mightHaveUrl = true;
        break;
      }
    }
    if (mightHaveUrl) break;
  }
  if (!mightHaveUrl) return;

  final textBuf = StringBuffer();
  final unitRows = <int>[];
  final unitCols = <int>[];
  final unitWidths = <int>[];

  void emitCodePoint(int cp, int row, int col, int width) {
    final prevLen = textBuf.length;
    textBuf.writeCharCode(cp);
    final units = textBuf.length - prevLen;
    for (var i = 0; i < units; i++) {
      unitRows.add(row);
      unitCols.add(col);
      unitWidths.add(width);
    }
  }

  for (var r = logicalStart; r <= logicalEnd; r++) {
    final line = buffer.lineAtVirtualRow(r);
    if (line == null) break;
    final maxCols = line.storedCols;

    var lastGlyph = -1;
    for (var c = 0; c < maxCols; c++) {
      if ((line.getAttrs(c) & kAttrInvisible) == 0 &&
          line.getCodePoint(c) != 0) {
        lastGlyph = c;
      }
    }
    if (lastGlyph < 0) continue;

    for (var c = 0; c <= lastGlyph; c++) {
      final cp = line.getCodePoint(c);
      final invisible = (line.getAttrs(c) & kAttrInvisible) != 0;
      if (cp != 0 && !invisible) {
        final width = line.getWidth(c) == 2 ? 2 : 1;
        emitCodePoint(cp, r, c, width);
        final extra = line.getCombining(c);
        if (extra != null) {
          for (final comb in extra) {
            emitCodePoint(comb, r, c, width);
          }
        }
      } else {
        final isWideTrailer =
            c > 0 && line.getWidth(c - 1) == 2 && line.getWidth(c) == 0;
        if (!isWideTrailer) {
          emitCodePoint(0x20, r, c, 1);
        }
      }
    }
  }

  final text = textBuf.toString();
  if (text.isEmpty) return;

  var searchFrom = 0;
  while (searchFrom < text.length) {
    final schemeMatch = _schemePattern.firstMatch(text.substring(searchFrom));
    if (schemeMatch == null) break;
    final start = searchFrom + schemeMatch.start;
    var rawEnd = start + (schemeMatch.end - schemeMatch.start);
    var parenDepth = 0;
    var bracketDepth = 0;
    while (rawEnd < text.length) {
      final cu = text.codeUnitAt(rawEnd);
      if (_isExcludedUrlCodeUnit(cu)) break;
      if (cu == 0x28 /* ( */ ) {
        parenDepth += 1;
      } else if (cu == 0x29 /* ) */ ) {
        if (parenDepth == 0) break;
        parenDepth -= 1;
      } else if (cu == 0x5B /* [ */ ) {
        bracketDepth += 1;
      } else if (cu == 0x5D /* ] */ ) {
        if (bracketDepth == 0) break;
        bracketDepth -= 1;
      }
      rawEnd += 1;
    }
    searchFrom = rawEnd > start ? rawEnd : start + 1;
    final end = _trimTrailingPunctuation(text, start, rawEnd);
    if (end <= start) continue;

    final candidate = text.substring(start, end);
    final uri = Uri.tryParse(candidate);
    if (uri == null) continue;
    final scheme = uri.scheme.toLowerCase();
    if (scheme != 'http' && scheme != 'https') continue;
    if (uri.host.isEmpty) continue;
    if (candidate.length <= scheme.length + 3) continue;

    final segments = _buildSegments(
      unitRows: unitRows,
      unitCols: unitCols,
      unitWidths: unitWidths,
      start: start,
      end: end,
    );
    if (segments.isEmpty) continue;
    if (minLastSegmentRow != null &&
        segments.last.virtualRow < minLastSegmentRow) {
      continue;
    }

    out.add(TerminalLink(url: candidate, uri: uri, segments: segments));
  }
}

int _trimTrailingPunctuation(String text, int start, int end) {
  while (end > start) {
    final cu = text.codeUnitAt(end - 1);
    if (cu == 0x2E /* . */ ||
        cu == 0x2C /* , */ ||
        cu == 0x3B /* ; */ ||
        cu == 0x3A /* : */ ||
        cu == 0x21 /* ! */ ||
        cu == 0x3F /* ? */ ||
        cu == 0x27 /* ' */ ||
        cu == 0x22 /* " */ ||
        cu == 0x60 /* ` */ ||
        cu == 0x3E /* > */ ||
        cu == 0x3C /* < */ ||
        cu == 0x5C /* \ */ ||
        cu == 0x7C /* | */ ||
        cu == 0x7D /* } */ ||
        cu == 0x7B /* { */ ) {
      end -= 1;
      continue;
    }
    if (cu == 0x29 /* ) */ ) {
      if (_countCodeUnit(text, start, end, 0x29) >
          _countCodeUnit(text, start, end, 0x28)) {
        end -= 1;
        continue;
      }
      break;
    }
    if (cu == 0x5D /* ] */ ) {
      if (_countCodeUnit(text, start, end, 0x5D) >
          _countCodeUnit(text, start, end, 0x5B)) {
        end -= 1;
        continue;
      }
      break;
    }
    break;
  }
  return end;
}

int _countCodeUnit(String text, int start, int end, int target) {
  var count = 0;
  for (var i = start; i < end; i++) {
    if (text.codeUnitAt(i) == target) {
      count += 1;
    }
  }
  return count;
}

List<TerminalLinkSegment> _buildSegments({
  required List<int> unitRows,
  required List<int> unitCols,
  required List<int> unitWidths,
  required int start,
  required int end,
}) {
  final segments = <TerminalLinkSegment>[];
  int? curRow;
  var curStartCol = 0;
  var curEndCol = 0;

  for (var i = start; i < end; i++) {
    final r = unitRows[i];
    final c = unitCols[i];
    final w = unitWidths[i];
    if (curRow == null) {
      curRow = r;
      curStartCol = c;
      curEndCol = c + w;
    } else if (curRow == r) {
      curStartCol = min(curStartCol, c);
      curEndCol = max(curEndCol, c + w);
    } else {
      segments.add(
        TerminalLinkSegment(
          virtualRow: curRow,
          startCol: curStartCol,
          endCol: curEndCol,
        ),
      );
      curRow = r;
      curStartCol = c;
      curEndCol = c + w;
    }
  }

  if (curRow != null) {
    segments.add(
      TerminalLinkSegment(
        virtualRow: curRow,
        startCol: curStartCol,
        endCol: curEndCol,
      ),
    );
  }
  return segments;
}
