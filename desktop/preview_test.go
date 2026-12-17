package main

import (
	"bytes"
	"context"
	"encoding/base64"
	"image"
	"image/jpeg"
	"image/png"
	"strings"
	"testing"
	"time"

	"github.com/egoist/mygo/ui"
)

func imageBlock(t *testing.T, img image.Image, mediaType string) map[string]any {
	t.Helper()
	var b bytes.Buffer
	var err error
	if mediaType == "image/jpeg" {
		err = jpeg.Encode(&b, img, nil)
	} else {
		err = png.Encode(&b, img)
	}
	if err != nil {
		t.Fatal(err)
	}
	return map[string]any{"type": "image", "source": map[string]any{
		"type": "base64", "media_type": mediaType, "data": base64.StdEncoding.EncodeToString(b.Bytes()),
	}}
}

func awaitPreview(t *testing.T, tt *ui.Tester, label string, count int) {
	t.Helper()
	deadline := time.Now().Add(3 * time.Second)
	for time.Now().Before(deadline) {
		// FollowEnd animates; move the test clock so the list settles on
		// the new attachments within the deadline.
		tt.Advance(20 * time.Millisecond)
		tt.Frame()
		seen := 0
		for _, text := range tt.Texts() {
			if text == label {
				seen++
			}
		}
		if seen >= count {
			// Let a smooth follow-end settle before the test reaches for
			// one of the rows it may still be gliding into view.
			tt.Advance(300 * time.Millisecond)
			tt.Frame()
			return
		}
		time.Sleep(5 * time.Millisecond)
	}
	t.Fatalf("preview %q missing: %v", label, tt.Texts())
}

func TestToolImages(t *testing.T) {
	a := testApp()
	a.selected.Set(1)
	a.onToolCall(map[string]any{"name": "chrome_screenshot", "id": "one"})
	tt := ui.NewTester(a.view, 960, 680)
	if tt.HasText("预览图片") {
		t.Fatal("preview appeared before result")
	}
	first := imageBlock(t, image.NewRGBA(image.Rect(0, 0, 80, 40)), "image/png")
	second := imageBlock(t, image.NewRGBA(image.Rect(0, 0, 48, 72)), "image/jpeg")
	a.onToolResult(map[string]any{"name": "chrome_screenshot", "id": "one", "content": "ok", "images": []any{
		first, map[string]any{"type": "document", "title": "sample.pdf"}, second, first, second,
	}})
	awaitPreview(t, tt, "80 × 40", 2)
	if !tt.HasText("sample.pdf") || !tt.HasText("+1") || tt.HasText("预览图片 4") {
		t.Fatal(tt.Texts())
	}
	if err := tt.Click("预览图片 1"); err != nil {
		t.Fatal(err)
	}
	if !tt.HasText("1 / 4") {
		t.Fatal(tt.Texts())
	}
	if err := tt.Click("下一张"); err != nil {
		t.Fatal(err)
	}
	awaitPreview(t, tt, "48 × 72", 2)
	if !tt.HasText("2 / 4") {
		t.Fatal(tt.Texts())
	}
	tt.Key(0, ui.KeyEscape)
	if a.gallery.Peek() != nil {
		t.Fatal("Escape did not dismiss the preview")
	}
	if err := tt.Click("+1"); err != nil {
		t.Fatal(err)
	}
	if !tt.HasText("4 / 4") {
		t.Fatal(tt.Texts())
	}
	a.resetTranscript()
	tt.Frame()
	if a.gallery.Peek() != nil || tt.HasText("预览图片") {
		t.Fatal("gallery leaked into the next conversation")
	}
	if refs := tt.Untracked(); len(refs) != 0 {
		t.Fatal(refs)
	}
}

func TestUserImagesPreview(t *testing.T) {
	a := testApp()
	a.selected.Set(1)
	block := imageBlock(t, image.NewRGBA(image.Rect(0, 0, 80, 40)), "image/png")
	a.applyEvent(0, map[string]any{
		"type": "user", "text": "看看 " + imagePlaceholder(1),
		"attachments": []any{imagePlaceholder(1) + " (image, 88 B)"},
		"images":      []any{block},
	})
	tt := ui.NewTester(a.view, 960, 680)
	awaitPreview(t, tt, "80 × 40", 1)
	if err := tt.Click("预览图片 1"); err != nil {
		t.Fatal(err)
	}
	if a.gallery.Peek() == nil || !tt.HasText("图片预览") {
		t.Fatalf("user image did not open the gallery: %v", tt.Texts())
	}
	tt.Key(0, ui.KeyEscape)
	if a.gallery.Peek() != nil {
		t.Fatal("Escape did not dismiss the user image preview")
	}
}

func TestDraftImageThumbnailPreview(t *testing.T) {
	a := testApp()
	var buf bytes.Buffer
	if err := png.Encode(&buf, image.NewRGBA(image.Rect(0, 0, 32, 24))); err != nil {
		t.Fatal(err)
	}
	a.imgSeq = 1
	a.imgData[1] = pastedImage{mediaType: "image/png", data: buf.Bytes()}
	a.draft.Set("看看这张图 " + imagePlaceholder(1))
	tt := ui.NewTester(a.view, 950, 630)
	awaitPreview(t, tt, "32 × 24", 1)
	if err := tt.Click("预览图片 1"); err != nil {
		t.Fatal(err)
	}
	if a.gallery.Peek() == nil || !tt.HasText("图片 1") {
		t.Fatalf("draft image did not open the gallery: %v", tt.Texts())
	}
	tt.Key(0, ui.KeyEscape)
	if a.gallery.Peek() != nil {
		t.Fatal("Escape did not dismiss the draft image preview")
	}
	if err := tt.Click("移除图片 1"); err != nil {
		t.Fatal(err)
	}
	if len(a.takeImages(a.draft.Peek())) != 0 {
		t.Fatal("draft image was not removed")
	}
}

func TestToolImageLimits(t *testing.T) {
	invalid := func(kind, data string) map[string]any {
		return map[string]any{"type": "image", "source": map[string]any{"type": kind, "media_type": "image/png", "data": data}}
	}
	items := toolAttachments([]any{
		invalid("url", "https://example.org/test.png"), invalid("base64", "not base64"),
		invalid("base64", strings.Repeat("A", base64.StdEncoding.EncodedLen(maxPreviewBytes)+1)),
		imageBlock(t, image.NewRGBA(image.Rect(0, 0, 17000, 1)), "image/png"),
	})
	if len(items) != 4 || items[0].data != "" || items[2].data != "" {
		t.Fatal("unexpected attachment retention")
	}
	for i, item := range items {
		if p := item.decode(context.Background(), 400); p.bitmap != nil || p.label == "" {
			t.Errorf("invalid image %d: %+v", i, p)
		}
	}
}
