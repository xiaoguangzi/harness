package main

import (
	"encoding/json"
	"fmt"
	"strings"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
)

// The CLI renders a successful edit or write as a compact unified diff
// (src/cli/diff.rs): a right-aligned line-number column, a one-char
// marker, dim context, red removals, green additions, a dim ⋮ between
// hunks, and a cap on how many rows show. This reproduces that view from
// the tool input the web API carries.

const (
	diffContext    = 3  // context lines kept around each hunk
	diffMaxRows    = 40 // body rows shown before "… +N more"
	diffNewFileMax = 10 // rows shown for a brand-new file
)

type diffRowKind byte

const (
	diffRowContext diffRowKind = iota
	diffRowRemoved
	diffRowAdded
	diffRowGap
)

type diffRow struct {
	Kind diffRowKind
	// OldNum and NewNum make the two sides of a unified diff explicit. Num is
	// kept as the primary number for the compact test representation.
	OldNum int
	NewNum int
	Num    int
	Text   string
}

// fileDiff is a prepared diff: the rows to show, the number column width,
// how many rows were left out, and a summary line. The summary is a
// function evaluated when the card renders.
type fileDiff struct {
	Rows    []diffRow
	Width   int
	Hidden  int
	Path    string
	Added   int
	Removed int
	Total   int
	Summary func() string
}

// cleanLine makes a line display-safe, as the CLI's text::printable does:
// tabs widen, control characters become a replacement char.
func cleanLine(line string) string {
	line = strings.ReplaceAll(line, "\t", "    ")
	line = strings.TrimRight(line, "\r")
	var b strings.Builder
	b.Grow(len(line) + 4)
	for _, r := range line {
		switch {
		case r == '\n':
			b.WriteRune(' ')
		case r < 0x20:
			b.WriteRune('\uFFFD')
		default:
			b.WriteRune(r)
		}
	}
	return b.String()
}

type diffOp struct {
	kind   byte // 'e' equal, 'd' removed, 'i' added
	oi, ni int
}

// textLines splits like Rust's str::lines: a final newline does not add
// an empty last line.
func textLines(text string) []string {
	if text == "" {
		return nil
	}
	lines := strings.Split(text, "\n")
	if len(lines) > 1 && lines[len(lines)-1] == "" {
		lines = lines[:len(lines)-1]
	}
	return lines
}

// diffOps is a line-level LCS diff of two texts. Past a size the table
// would blow up it treats the whole text as a replacement.
func diffOps(oldText, newText string) []diffOp {
	oldLines := textLines(oldText)
	newLines := textLines(newText)
	n, m := len(oldLines), len(newLines)
	if n*m > 4_000_000 {
		ops := make([]diffOp, 0, n+m)
		for i := 0; i < n; i++ {
			ops = append(ops, diffOp{'d', i, 0})
		}
		for j := 0; j < m; j++ {
			ops = append(ops, diffOp{'i', 0, j})
		}
		return ops
	}
	dp := make([][]int, n+1)
	for i := range dp {
		dp[i] = make([]int, m+1)
	}
	for i := n - 1; i >= 0; i-- {
		for j := m - 1; j >= 0; j-- {
			switch {
			case oldLines[i] == newLines[j]:
				dp[i][j] = dp[i+1][j+1] + 1
			case dp[i+1][j] >= dp[i][j+1]:
				dp[i][j] = dp[i+1][j]
			default:
				dp[i][j] = dp[i][j+1]
			}
		}
	}
	ops := make([]diffOp, 0, n+m)
	i, j := 0, 0
	for i < n && j < m {
		switch {
		case oldLines[i] == newLines[j]:
			ops = append(ops, diffOp{'e', i, j})
			i++
			j++
		case dp[i+1][j] >= dp[i][j+1]:
			ops = append(ops, diffOp{'d', i, j})
			i++
		default:
			ops = append(ops, diffOp{'i', i, j})
			j++
		}
	}
	for ; i < n; i++ {
		ops = append(ops, diffOp{'d', i, 0})
	}
	for ; j < m; j++ {
		ops = append(ops, diffOp{'i', 0, j})
	}
	return ops
}

// groupDiff lays ops out as CLI rows: each change keeps diffContext
// context lines, hunks are separated by a gap, removed rows carry the old
// line number and context/added rows the new one, and beyond diffMaxRows
// the rest is counted as hidden.
func groupDiff(ops []diffOp, oldLines, newLines []string) (rows []diffRow, hidden int) {
	included := make([]bool, len(ops))
	for i := 0; i < len(ops); i++ {
		if ops[i].kind == 'e' {
			continue
		}
		included[i] = true
		for k := 1; k <= diffContext && i-k >= 0 && ops[i-k].kind == 'e'; k++ {
			included[i-k] = true
		}
		for k := 1; k <= diffContext && i+k < len(ops) && ops[i+k].kind == 'e'; k++ {
			included[i+k] = true
		}
	}

	oldNo, newNo := 1, 1
	emitted, shown, skipped, capped := 0, false, 0, false
	for i := range ops {
		var num int
		switch ops[i].kind {
		case 'e':
			num = newNo
		case 'd':
			num = oldNo
		default:
			num = newNo
		}
		switch ops[i].kind {
		case 'e':
			oldNo++
			newNo++
		case 'd':
			oldNo++
		default:
			newNo++
		}
		if !included[i] {
			skipped++
			continue
		}
		if capped {
			hidden++
			continue
		}
		if shown && skipped > 0 {
			rows = append(rows, diffRow{Kind: diffRowGap})
			skipped = 0
		}
		if emitted >= diffMaxRows {
			capped = true
			hidden++
			continue
		}
		emitted++
		shown = true
		var kind diffRowKind
		var text string
		switch ops[i].kind {
		case 'e':
			kind, text = diffRowContext, cleanLine(newLines[ops[i].ni])
		case 'd':
			kind, text = diffRowRemoved, cleanLine(oldLines[ops[i].oi])
		default:
			kind, text = diffRowAdded, cleanLine(newLines[ops[i].ni])
		}
		row := diffRow{Kind: kind, Num: num, Text: text}
		switch ops[i].kind {
		case 'e':
			row.OldNum, row.NewNum = oldNo-1, newNo-1
		case 'd':
			row.OldNum = oldNo - 1
		default:
			row.NewNum = newNo - 1
		}

		rows = append(rows, row)
	}
	return rows, hidden
}

func diffNumberWidth(rows []diffRow) int {
	width := 1
	for _, r := range rows {
		if r.Kind == diffRowGap {
			continue
		}
		for _, number := range []int{r.OldNum, r.NewNum, r.Num} {
			if d := len(fmt.Sprint(number)); number > 0 && d > width {
				width = d
			}
		}
	}
	return width
}

// editRows diffs an edit's old_string against its new_string and counts
// the additions and removals over the whole hunk.
func editRows(oldStr, newStr string) (rows []diffRow, hidden, added, removed int) {
	oldLines := textLines(oldStr)
	newLines := textLines(newStr)
	ops := diffOps(oldStr, newStr)
	for _, op := range ops {
		switch op.kind {
		case 'i':
			added++
		case 'd':
			removed++
		}
	}
	rows, hidden = groupDiff(ops, oldLines, newLines)
	return rows, hidden, added, removed
}

// Only a new file is all additions. For an overwrite we have no baseline.
func writeRows(content string, created bool) (rows []diffRow, hidden, total int) {
	lines := textLines(content)
	total = len(lines)
	limit := diffMaxRows
	kind := diffRowContext
	if created {
		kind = diffRowAdded
		limit = diffNewFileMax
	}
	rows = make([]diffRow, 0, min(limit, total))
	for i := 0; i < total && i < limit; i++ {
		rows = append(rows, diffRow{Kind: kind, Num: i + 1, NewNum: i + 1, Text: cleanLine(lines[i])})
	}
	return rows, total - len(rows), total
}

// parseToolInput reads a tool call's pretty-printed input back into a map.
func parseToolInput(raw string) map[string]any {
	if raw == "" {
		return nil
	}
	var m map[string]any
	if json.Unmarshal([]byte(raw), &m) != nil {
		return nil
	}
	return m
}

// computeFileDiff builds the diff for an edit or write call, or reports
// that there is none to build.
func computeFileDiff(it *chatItem) (fileDiff, bool) {
	in := parseToolInput(it.ToolInput)
	if in == nil {
		return fileDiff{}, false
	}
	path := asString(in["path"])
	if path == "" {
		return fileDiff{}, false
	}
	switch it.ToolName {
	case "edit":
		oldStr, _ := in["old_string"].(string)
		newStr, _ := in["new_string"].(string)
		if oldStr == "" && newStr == "" {
			return fileDiff{}, false
		}
		rows, hidden, added, removed := editRows(oldStr, newStr)
		if added == 0 && removed == 0 {
			return fileDiff{Summary: func() string { return path + " 无改动" }}, true
		}
		return fileDiff{
			Rows: rows, Width: diffNumberWidth(rows), Hidden: hidden,
			Path: path, Added: added, Removed: removed,
			Summary: func() string {
				return fmt.Sprintf("编辑 %s：新增 %d 行，删除 %d 行", path, added, removed)
			},
		}, true
	case "write":
		content, ok := in["content"].(string)
		if !ok {
			return fileDiff{}, false
		}
		created := reviewVerb(it) == "新建"
		rows, hidden, total := writeRows(content, created)
		added := 0
		if created {
			added = total
		}
		return fileDiff{
			Rows: rows, Width: diffNumberWidth(rows), Hidden: hidden,
			Path: path, Added: added, Total: total,
			Summary: func() string {
				verb := reviewVerb(it)
				return fmt.Sprintf("%s %s（%d 行）", verb, path, total)
			},
		}, true
	}
	return fileDiff{}, false
}

// fileDiffBody is the expanded body of an edit or write card: the CLI's
// diff instead of the raw JSON.
func (a *app) fileDiffBody(it *chatItem) {
	d, ok := computeFileDiff(it)
	if !ok {
		ui.ScrollView().Style(s.MaxHeight(200)).Children(func() {
			ui.Text(it.ToolInput).Style(monoStyle, mutedStyle).Selectable()
		})
		return
	}
	ui.Column().Style(s.Gap(5), s.MinWidth(0)).Children(func() {
		ui.Row().Style(s.Gap(10), s.Align(s.Center), s.MinWidth(0)).Children(func() {
			ui.Text(d.Path).Style(monoStyle, s.FontWeight(s.Bold), s.SingleLine(true), s.Grow(1)).TooltipTruncated()
			if d.Added > 0 {
				ui.Text(fmt.Sprintf("+%d", d.Added)).Style(monoStyle, s.TextColor(s.Palette.Success), s.FontWeight(s.Bold))
			}
			if d.Removed > 0 {
				ui.Text(fmt.Sprintf("−%d", d.Removed)).Style(monoStyle, s.TextColor(s.Palette.Danger), s.FontWeight(s.Bold))
			}
		})
		ui.Box().Style(s.Height(1), s.Background(s.Palette.Border))
		ui.ScrollView().Style(s.MaxHeight(340)).Children(func() {
			ui.Column().Style(s.Gap(0), s.MinWidth(0)).Children(func() {
				for _, r := range d.Rows {
					a.diffRowView(r, d.Width)
				}
				if d.Hidden > 0 {
					ui.Text(fmt.Sprintf("… 还有 %d 行未显示（审阅此改动可查看完整内容）", d.Hidden)).Style(monoStyle, mutedStyle)
				}
			}).Selectable()
		})
	})
}

// diffRowView paints a GitHub-style unified row with old/new line numbers,
// a colored marker, and a subtle full-row tint for changes.
func (a *app) diffRowView(r diffRow, width int) {
	if r.Kind == diffRowGap {
		ui.Text(strings.Repeat(" ", width*2+5)+"⋮").Style(monoStyle, mutedStyle)
		return
	}
	mark, color := " ", s.Palette.TextMuted
	style := s.Of(monoStyle, s.TextColor(color), s.SingleLine(true))
	oldNum, newNum := strings.Repeat(" ", width), strings.Repeat(" ", width)
	if r.OldNum > 0 {
		oldNum = fmt.Sprintf("%*d", width, r.OldNum)
	}
	if r.NewNum > 0 {
		newNum = fmt.Sprintf("%*d", width, r.NewNum)
	}
	switch r.Kind {
	case diffRowRemoved:
		mark, color = "−", s.Palette.Danger
		style = s.Of(monoStyle, s.TextColor(color), s.Background(color.Alpha(0.1)), s.SingleLine(true))
	case diffRowAdded:
		mark, color = "+", s.Palette.Success
		style = s.Of(monoStyle, s.TextColor(color), s.Background(color.Alpha(0.1)), s.SingleLine(true))
	}
	ui.Text(fmt.Sprintf("%s %s %s %s", oldNum, newNum, mark, r.Text)).
		Style(style).TooltipTruncated()
}

// permissionFilePreview is what the CLI's approval prompt shows for an
// edit or write (src/cli/approve.rs): a few red old lines and green new
// lines for an edit, a line count for a write — not the raw JSON.
func (a *app) permissionFilePreview(it *chatItem) {
	in := parseToolInput(it.ToolInput)
	if in == nil {
		return
	}
	path := asString(in["path"])
	ui.Column().Style(s.Gap(2), s.MinWidth(0)).Children(func() {
		ui.Text(path).Style(smallStyle, s.SingleLine(true))
		if it.ToolName == "edit" {
			oldStr, _ := in["old_string"].(string)
			newStr, _ := in["new_string"].(string)
			for _, line := range takeLines(oldStr, 4) {
				ui.Text("- "+line).Style(monoStyle, s.TextColor(s.Palette.Danger), s.SingleLine(true))
			}
			for _, line := range takeLines(newStr, 4) {
				ui.Text("+ "+line).Style(monoStyle, s.TextColor(s.Palette.Success), s.SingleLine(true))
			}
			return
		}
		content, _ := in["content"].(string)
		_, _, total := writeRows(content, false)
		ui.Text(fmt.Sprintf("将写入 %d 行。", total)).Style(smallStyle, mutedStyle)
	})
}

// takeLines returns the first n lines of a text, cleaned.
func takeLines(text string, n int) []string {
	lines := textLines(text)
	if len(lines) > n {
		lines = lines[:n]
	}
	out := make([]string, 0, len(lines))
	for _, l := range lines {
		out = append(out, cleanLine(l))
	}
	return out
}
