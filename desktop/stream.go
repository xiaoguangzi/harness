package main

import (
	"bufio"
	"bytes"
	"io"
	"strconv"
	"strings"
)

// scanSSE reads a text/event-stream reply, giving fn each event's id and
// data. Lines are read whole, however long, since a tool result can be
// megabytes.
func scanSSE(r io.Reader, fn func(seq int64, data []byte)) error {
	br := bufio.NewReaderSize(r, 64<<10)
	var (
		id       int64
		data     strings.Builder
		haveData bool
	)
	for {
		line, err := br.ReadString('\n')
		if err != nil && err != io.EOF {
			return err
		}
		line = strings.TrimSuffix(line, "\n")
		line = strings.TrimSuffix(line, "\r")
		if line == "" {
			if haveData {
				if cbErr := sseDispatch(id, data.String(), fn); cbErr != nil {
					return cbErr
				}
				data.Reset()
				haveData = false
			}
		} else if !strings.HasPrefix(line, ":") {
			field, value, _ := strings.Cut(line, ":")
			value = strings.TrimPrefix(value, " ")
			switch field {
			case "id":
				if n, parseErr := strconv.ParseInt(value, 10, 64); parseErr == nil {
					id = n
				}
			case "data":
				if haveData {
					data.WriteByte('\n')
				}
				data.WriteString(value)
				haveData = true
			}
		}
		if err == io.EOF {
			if haveData {
				_ = sseDispatch(id, data.String(), fn)
			}
			return nil
		}
	}
}

func sseDispatch(id int64, data string, fn func(int64, []byte)) error {
	if data == "" {
		return nil
	}
	if !bytes.HasPrefix([]byte(data), []byte("{")) {
		return nil
	}
	fn(id, []byte(data))
	return nil
}
