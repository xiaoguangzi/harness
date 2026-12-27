"""High-craft Excel (.xlsx) financial-model & reporting helpers for openpyxl."""

from __future__ import annotations

from typing import Optional

from openpyxl.chart import BarChart, LineChart, PieChart, Reference
from openpyxl.styles import Alignment, Border, Font, PatternFill, Side
from openpyxl.utils import get_column_letter

from . import Palette, display_width, get_palette, resolve_fonts


FMT_USD = '$#,##0;($#,##0);"-"'
FMT_USD_DEC = '$#,##0.00;($#,##0.00);"-"'
FMT_CNY = '¥#,##0;(¥#,##0);"-"'
FMT_INT = '#,##0;(#,##0);"-"'
FMT_DEC = '#,##0.00;(#,##0.00);"-"'
FMT_PCT = "0.0%"
FMT_MULT = '0.0"x"'
FMT_DATE = "yyyy-mm-dd"


def _font_name() -> str:
    latin, cjk, _ = resolve_fonts()
    return cjk if cjk in ("PingFang SC", "Microsoft YaHei") else latin


def style_title_block(
    ws,
    title: str,
    subtitle: str = "",
    cols: int = 6,
    palette: Optional[Palette] = None,
) -> None:
    pal = palette or get_palette("executive")
    fname = _font_name()
    ws.views.sheetView[0].showGridLines = True
    ws.cell(1, 1, title).font = Font(name=fname, size=15, bold=True, color=pal.primary)
    ws.row_dimensions[1].height = 26
    if subtitle:
        ws.cell(2, 1, subtitle).font = Font(name=fname, size=9.5, italic=True, color=pal.muted)
        ws.row_dimensions[2].height = 18
    bottom = Side(style="medium", color=pal.accent)
    for col in range(1, max(2, cols) + 1):
        ws.cell(2 if subtitle else 1, col).border = Border(bottom=bottom)


def style_section_header(ws, row: int, text: str, cols: int, palette: Optional[Palette] = None) -> None:
    pal = palette or get_palette("executive")
    fname = _font_name()
    ws.cell(row, 1, text)
    fill = PatternFill("solid", fgColor=pal.surface)
    font = Font(name=fname, size=10.5, bold=True, color=pal.primary)
    bottom = Side(style="thin", color=pal.border)
    for col in range(1, cols + 1):
        cell = ws.cell(row, col)
        cell.fill = fill
        cell.font = font
        cell.border = Border(bottom=bottom)
    ws.row_dimensions[row].height = 22


def style_header_row(ws, row: int, start_col: int, end_col: int, palette: Optional[Palette] = None, numeric_from_col: int = 2) -> None:
    pal = palette or get_palette("executive")
    fname = _font_name()
    fill = PatternFill("solid", fgColor=pal.primary)
    font = Font(name=fname, size=10, bold=True, color="FFFFFF")
    ws.row_dimensions[row].height = 24
    for col in range(start_col, end_col + 1):
        cell = ws.cell(row, col)
        cell.fill = fill
        cell.font = font
        horiz = "right" if col >= numeric_from_col else "left"
        cell.alignment = Alignment(horizontal=horiz, vertical="center", wrap_text=True)


def style_data_cell(
    cell,
    kind: str = "formula",
    num_format: Optional[str] = None,
    bold: bool = False,
    italic: bool = False,
    palette: Optional[Palette] = None,
) -> None:
    """Style a workbook cell using financial-modeling color conventions."""
    pal = palette or get_palette("executive")
    fname = _font_name()
    color_map = {
        "input": "0000FF",
        "formula": pal.ink,
        "link": "008000",
        "label": pal.ink,
        "text": pal.ink,
    }
    cell.font = Font(name=fname, size=10, bold=bold, italic=italic, color=color_map.get(kind, pal.ink))
    if kind == "input":
        cell.fill = PatternFill("solid", fgColor="F2F6FC")
    horiz = "left" if kind in ("label", "text") else "right"
    cell.alignment = Alignment(horizontal=horiz, vertical="center")
    cell.border = Border(bottom=Side(style="hair", color=pal.border))
    if num_format:
        cell.number_format = num_format


def style_total_row(
    ws,
    row: int,
    start_col: int,
    end_col: int,
    subtotal: bool = False,
    num_format: Optional[str] = None,
    palette: Optional[Palette] = None,
) -> None:
    pal = palette or get_palette("executive")
    fname = _font_name()
    fill = PatternFill("solid", fgColor=pal.surface)
    border = Border(
        top=Side(style="thin", color=pal.primary),
        bottom=Side(style="thin" if subtotal else "double", color=pal.primary),
    )
    ws.row_dimensions[row].height = 22
    for col in range(start_col, end_col + 1):
        cell = ws.cell(row, col)
        cell.fill = fill
        cell.border = border
        cell.font = Font(name=fname, size=10, bold=True, color=pal.primary)
        cell.alignment = Alignment(horizontal="left" if col == start_col else "right", vertical="center")
        if num_format and col > start_col:
            cell.number_format = num_format


def autofit_columns(ws, min_width: float = 11.0, max_width: float = 42.0, padding: float = 4.0) -> None:
    """Auto-fit column widths with CJK double-width support and numeric padding."""
    for col_cells in ws.columns:
        col_idx = col_cells[0].column
        best = min_width
        for cell in col_cells:
            if cell.row in (1, 2):
                continue
            val = cell.value
            if val is None:
                continue
            text = str(val)
            if text.startswith("="):
                w = 13.0
            else:
                w = max((display_width(line) for line in text.splitlines()), default=0.0)
                if isinstance(val, (int, float)):
                    w = max(w + 3.0, 11.0)
            best = max(best, w + padding)
        ws.column_dimensions[get_column_letter(col_idx)].width = min(best, max_width)


def setup_print(ws, landscape: bool = True, fit_width: int = 1, fit_height: int = 0) -> None:
    ws.page_setup.orientation = ws.ORIENTATION_LANDSCAPE if landscape else ws.ORIENTATION_PORTRAIT
    ws.page_setup.paperSize = ws.PAPERSIZE_A4
    ws.sheet_properties.pageSetUpPr.fitToPage = True
    ws.page_setup.fitToWidth = fit_width
    ws.page_setup.fitToHeight = fit_height


def add_native_chart(
    ws,
    kind: str,
    title: str,
    data_min_col: int,
    data_max_col: int,
    data_min_row: int,
    data_max_row: int,
    cat_min_col: int,
    cat_max_col: int,
    cat_row: int,
    anchor: str,
    width_cm: float = 16.0,
    height_cm: float = 9.0,
    from_rows: bool = True,
    palette: Optional[Palette] = None,
):
    pal = palette or get_palette("executive")
    kind_l = kind.lower()
    if kind_l == "line":
        chart = LineChart()
    elif kind_l == "pie":
        chart = PieChart()
    else:
        chart = BarChart()
        chart.type = "bar" if kind_l == "hbar" else "col"
    chart.title = title
    chart.style = 10
    chart.width = width_cm
    chart.height = height_cm
    chart.legend.position = "b"

    data = Reference(
        ws,
        min_col=data_min_col,
        max_col=data_max_col,
        min_row=data_min_row,
        max_row=data_max_row,
    )
    cats = Reference(
        ws,
        min_col=cat_min_col,
        max_col=cat_max_col,
        min_row=cat_row,
        max_row=cat_row,
    )
    chart.add_data(data, from_rows=from_rows, titles_from_data=False)
    chart.set_categories(cats)
    for idx, series in enumerate(chart.series):
        color = pal.series[idx % len(pal.series)]
        if kind_l == "line":
            series.graphicalProperties.line.solidFill = color
            series.graphicalProperties.line.width = 25000
        elif kind_l != "pie":
            series.graphicalProperties.solidFill = color
            series.graphicalProperties.line.solidFill = color
    ws.add_chart(chart, anchor)
    return chart
