package main

import (
	"bytes"
	"context"
	"encoding/base64"
	"fmt"
	"image"
	_ "image/jpeg"
	_ "image/png"
	"slices"

	s "github.com/egoist/mygo/style"
	"github.com/egoist/mygo/ui"
)

const (
	maxPreviewBytes  = 8 << 20
	maxPreviewPixels = 16_000_000
	thumbnailCount   = 3
)

type toolAttachment struct {
	title, data, note string
	document          bool
}

type imageGallery struct {
	images []toolAttachment
	start  int
}

// Live events and replay both use content blocks. Never fetch a URL or
// retain the payload of a document we can't display.
func toolAttachments(value any) []toolAttachment {
	var attachments []toolAttachment
	for _, raw := range asSlice(value) {
		block := asMap(raw)
		src := asMap(block["source"])
		data, _ := src["data"].(string)
		title, _ := block["title"].(string)
		item := toolAttachment{title: truncate(firstLine(title), 80)}
		switch {
		case block["type"] != "image":
			item.document = true
			item.title = orDefault(item.title, orDefault(asString(src["media_type"]), "文档"))
		case src["type"] != "base64" || (src["media_type"] != "image/png" && src["media_type"] != "image/jpeg"):
			item.note = "不支持的图片格式"
		case len(data) > base64.StdEncoding.EncodedLen(maxPreviewBytes):
			item.note = "图片超过 8 MB"
		default:
			item.data = data
		}
		attachments = append(attachments, item)
	}
	return attachments
}

// A group can contain many screenshots. Bound peak decode memory even
// when several visible rows request thumbnails at once.
var decodeSlots = make(chan struct{}, 2)

type previewBitmap struct {
	bitmap *ui.Bitmap
	label  string
}

func (item toolAttachment) decode(ctx context.Context, side int) previewBitmap {
	if item.note != "" {
		return previewBitmap{label: item.note}
	}
	select {
	case decodeSlots <- struct{}{}:
		defer func() { <-decodeSlots }()
	case <-ctx.Done():
		return previewBitmap{}
	}
	bad := previewBitmap{label: "图片无法解码"}
	data, err := base64.StdEncoding.DecodeString(item.data)
	if err != nil || len(data) > maxPreviewBytes {
		return bad
	}
	cfg, format, err := image.DecodeConfig(bytes.NewReader(data))
	if err != nil || (format != "png" && format != "jpeg") || cfg.Width <= 0 || cfg.Height <= 0 {
		return bad
	}
	if cfg.Width > maxPreviewPixels/cfg.Height || max(cfg.Width, cfg.Height) > 16384 {
		return previewBitmap{label: "图片尺寸过大"}
	}
	if ctx.Err() != nil {
		return previewBitmap{}
	}
	bitmap, err := ui.DecodeBitmapScaled(data, side)
	if err != nil {
		return bad
	}
	return previewBitmap{bitmap: bitmap, label: fmt.Sprintf("%d × %d", cfg.Width, cfg.Height)}
}

func previewImage(item toolAttachment, side int) {
	result := ui.NewAsync(nil, func(ctx context.Context, _ int) (previewBitmap, error) {
		return item.decode(ctx, side), nil
	})
	ui.Loading(func() { ui.Spinner() }, func() {
		ui.DynamicOn(result.Get, func(p previewBitmap) {
			if p.bitmap == nil {
				ui.Text(p.label).Style(smallStyle)
				return
			}
			ui.Image(p.bitmap).Fit(ui.Contain).Label(p.label).Style(s.Width(s.Fill), s.Grow(1), s.Height(0), s.MinHeight(0))
		})
	})
}

// Keep the thumbnails outside the nested tool scroller. The transcript's
// virtual list mounts just the visible groups; leaving one cancels loading.
func (a *app) attachmentStrip(group *chatItem) {
	attachments := ui.NewMemoFunc(func() []toolAttachment {
		var items []toolAttachment
		for _, tool := range group.Activity.Get() {
			items = append(items, tool.Attachments.Get()...)
		}
		return items
	}, slices.Equal[[]toolAttachment])
	a.attachmentRow(attachments.Get)
}

// attachmentRow shows images as thumbnails that open the gallery, and
// documents as a note; used for user messages and tool results.
func (a *app) attachmentRow(items func() []toolAttachment) {
	ui.Dynamic(func() {
		var images []toolAttachment
		for _, item := range items() {
			if item.document {
				ui.Text(item.title+" · 暂不支持文档预览").Style(smallStyle, s.SingleLine(true)).TooltipTruncated()
			} else {
				images = append(images, item)
			}
		}
		if len(images) == 0 {
			return
		}
		ui.Row().Style(s.Gap(8), s.MinWidth(0)).Children(func() {
			for i, item := range images[:min(len(images), thumbnailCount)] {
				label := fmt.Sprintf("预览图片 %d", i+1)
				ui.Button("").Label(label).Tooltip(orDefault(item.title, label)).Style(
					s.Direction(s.Vertical), flexCenter, s.Width(0), s.Grow(1), s.MaxWidth(220), s.MinWidth(0),
					s.Height(132), s.Padding(6), s.Radius(12), s.Cursor(s.CursorPointer),
					s.Background(s.Palette.Surface), s.BorderWidth(1), s.BorderColor(hairline),
					s.Hover(s.BorderColor(s.Palette.Accent.Alpha(0.55)), s.Background(s.Palette.SurfaceHover)),
				).OnClick(func() { a.gallery.Set(&imageGallery{images, i}) }).Children(func() {
					previewImage(item, 480)
				})
			}
			if len(images) > thumbnailCount {
				ui.Button(fmt.Sprintf("+%d", len(images)-thumbnailCount)).Style(pickerStyle).
					OnClick(func() { a.gallery.Set(&imageGallery{images, thumbnailCount}) })
			}
		})
	})
}

func (a *app) imageDialog() {
	ui.DialogFor(a.gallery, func(g *imageGallery, panel ui.Element) {
		index := ui.NewSignal(g.start)
		panel.Style(s.Width(s.Fill), s.MaxWidth(1400), s.Height(s.Fill), s.MaxHeight(1000), s.Padding(12), s.Gap(10))
		ui.Row().Style(s.Align(s.Center), s.Gap(10), s.PaddingLeft(6)).Children(func() {
			ui.Icon(iconImage).Style(s.Width(16), s.Height(16), mutedStyle)
			ui.Text(func() string { return orDefault(g.images[index.Get()].title, "图片预览") }).Style(titleStyle, s.Grow(1))
			if len(g.images) > 1 {
				ui.Button("上一张").Style(pickerStyle).Disabled(func() bool { return index.Get() == 0 }).OnClick(func() { index.Set(index.Peek() - 1) })
				ui.Text(func() string { return fmt.Sprintf("%d / %d", index.Get()+1, len(g.images)) }).Style(smallStyle)
				ui.Button("下一张").Style(pickerStyle).Disabled(func() bool { return index.Get()+1 == len(g.images) }).OnClick(func() { index.Set(index.Peek() + 1) })
			}
			ui.Button("关闭").Label("关闭图片预览").Style(pickerStyle).OnClick(func() { a.gallery.Set(nil) })
		})
		ui.Column().Style(s.Grow(1), s.MinHeight(0), flexCenter, s.Background(s.Palette.SurfaceHover), s.Radius(10)).Children(func() {
			ui.DynamicOn(index.Get, func(i int) { previewImage(g.images[i], 3200) })
		})
	})
}
