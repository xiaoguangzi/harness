package main

import (
	"fmt"
	"strings"
	"testing"
)

// renderRows formats rows the way diffRowView prints them, so tests can
// assert on the visible text.
func renderRows(rows []diffRow, width int) []string {
	out := make([]string, 0, len(rows))
	for _, r := range rows {
		if r.Kind == diffRowGap {
			out = append(out, "gap")
			continue
		}
		mark := " "
		switch r.Kind {
		case diffRowRemoved:
			mark = "-"
		case diffRowAdded:
			mark = "+"
		}
		oldNum, newNum := "", ""
		if r.OldNum > 0 {
			oldNum = fmt.Sprintf("%*d", width, r.OldNum)
		}
		if r.NewNum > 0 {
			newNum = fmt.Sprintf("%*d", width, r.NewNum)
		}
		out = append(out, fmt.Sprintf("%s %s %s %s", oldNum, newNum, mark, r.Text))
	}
	return out
}

func TestEditRowsSingleHunk(t *testing.T) {
	rows, hidden, added, removed := editRows("a\nb\nc\n", "a\nB\nc\n")
	if added != 1 || removed != 1 {
		t.Fatalf("added %d removed %d, want 1 and 1", added, removed)
	}
	if hidden != 0 {
		t.Errorf("hidden %d, want 0", hidden)
	}
	want := []string{"1 1   a", "2  - b", " 2 + B", "3 3   c"}
	got := renderRows(rows, diffNumberWidth(rows))
	if strings.Join(got, "|") != strings.Join(want, "|") {
		t.Errorf("rows %q, want %q", got, want)
	}
}

func TestEditRowsNoChange(t *testing.T) {
	rows, _, added, removed := editRows("same\n", "same\n")
	if added != 0 || removed != 0 || len(rows) != 0 {
		t.Errorf("added %d removed %d rows %d, want all zero", added, removed, len(rows))
	}
}

func TestEditRowsGapBetweenHunks(t *testing.T) {
	oldText := "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n"
	newText := "1\nX\n3\n4\n5\n6\n7\n8\n9\nY\n"
	rows, _, added, removed := editRows(oldText, newText)
	if added != 2 || removed != 2 {
		t.Fatalf("added %d removed %d, want 2 and 2", added, removed)
	}
	gaps := 0
	for _, r := range rows {
		if r.Kind == diffRowGap {
			gaps++
		}
	}
	if gaps != 1 {
		t.Errorf("%d gap rows, want 1 between the two hunks", gaps)
	}
}

func TestEditRowsCapsAndHidden(t *testing.T) {
	var oldLines, newLines []string
	for i := 1; i <= 60; i++ {
		oldLines = append(oldLines, fmt.Sprint(i))
		newLines = append(newLines, fmt.Sprint(i))
	}
	// Make every line differ so the hunk runs past the 40-row cap.
	for i := range newLines {
		newLines[i] = "changed " + newLines[i]
	}
	rows, hidden, _, _ := editRows(strings.Join(oldLines, "\n"), strings.Join(newLines, "\n"))
	body := 0
	for _, r := range rows {
		if r.Kind != diffRowGap {
			body++
		}
	}
	if body > diffMaxRows {
		t.Errorf("%d body rows shown, cap is %d", body, diffMaxRows)
	}
	if hidden == 0 {
		t.Error("no hidden rows counted though the diff is long")
	}
}

func TestWriteRowsCreatedCap(t *testing.T) {
	var lines []string
	for i := 1; i <= 12; i++ {
		lines = append(lines, "line "+fmt.Sprint(i))
	}
	content := strings.Join(lines, "\n") + "\n"
	rows, hidden, total := writeRows(content, true)
	if total != 12 {
		t.Fatalf("total %d, want 12", total)
	}
	if len(rows) != diffNewFileMax {
		t.Errorf("%d rows, want the %d-line new-file cap", len(rows), diffNewFileMax)
	}
	if hidden != 2 {
		t.Errorf("hidden %d, want 2", hidden)
	}
	for _, r := range rows {
		if r.Kind != diffRowAdded {
			t.Errorf("row %q is not an addition", r.Text)
		}
		if r.Num <= 0 {
			t.Errorf("row %q has no line number", r.Text)
		}
	}
}

func TestWriteRowsUpdatedCap(t *testing.T) {
	var lines []string
	for i := 1; i <= 100; i++ {
		lines = append(lines, "line "+fmt.Sprint(i))
	}
	rows, hidden, total := writeRows(strings.Join(lines, "\n"), false)
	if total != 100 {
		t.Fatalf("total %d, want 100", total)
	}
	if len(rows) != diffMaxRows {
		t.Errorf("%d rows, want the %d-row cap", len(rows), diffMaxRows)
	}
	if rows[0].Kind != diffRowContext {
		t.Error("overwrite shown as all insertions")
	}
	if hidden != 60 {
		t.Errorf("hidden %d, want 60", hidden)
	}
}

func TestCleanLine(t *testing.T) {
	if got := cleanLine("a\tb\r"); got != "a    b" {
		t.Errorf("cleanLine %q, want %q", got, "a    b")
	}
	if got := cleanLine("x\x01y"); got != "x\uFFFDy" {
		t.Errorf("cleanLine %q, want a replacement char", got)
	}
}

func TestEmptyFileAndDeletion(t *testing.T) {
	if _, _, total := writeRows("", true); total != 0 {
		t.Fatalf("empty file has %d lines", total)
	}
	if _, _, added, removed := editRows("delete me", ""); added != 0 || removed != 1 {
		t.Fatalf("deletion: +%d -%d", added, removed)
	}
}

func TestTextLinesDropsTrailingEmpty(t *testing.T) {
	if got := textLines("a\nb\n"); len(got) != 2 || got[1] != "b" {
		t.Errorf("textLines %q, want [a b]", got)
	}
	if got := textLines("a\n\n"); len(got) != 2 || got[1] != "" {
		t.Errorf("textLines %q, want [a <empty>]", got)
	}
}
