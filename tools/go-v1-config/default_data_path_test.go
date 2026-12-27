package node

import (
	"encoding/json"
	"errors"
	"os"
	"testing"
)

// TestWriteDefaultDataPaths writes the default data directory for every system, home directory and
// LOCALAPPDATA. It is no test: run.sh copies it into internal/node because defaultDataPathForOS is
// not exported. The parts are joined as on the system it runs on, also those for Windows.
func TestWriteDefaultDataPaths(t *testing.T) {
	type pathCase struct {
		OS           string `json:"os"`
		Home         string `json:"home"`
		LocalAppData string `json:"local_app_data"`
		DataPath     string `json:"data_path"`
	}
	var cases []pathCase
	for _, goos := range []string{"darwin", "windows", "linux", "freebsd"} {
		for _, home := range []string{"", "/home/op", "/home//op/../b/", "op", `C:\Users\op`} {
			for _, local := range []string{"", `C:\Users\op\AppData\Local`, "/local//app/"} {
				homeDir := func() (string, error) {
					if home == "" {
						return "", errors.New("not defined")
					}
					return home, nil
				}
				getenv := func(key string) string { return map[string]string{"LOCALAPPDATA": local}[key] }
				cases = append(cases, pathCase{goos, home, local, defaultDataPathForOS(goos, homeDir, getenv)})
			}
		}
	}
	raw, err := json.MarshalIndent(map[string]any{"commit": os.Getenv("GO_ZENON_V1_COMMIT"), "cases": cases}, "", " ")
	if err == nil {
		err = os.WriteFile(os.Getenv("DEFAULT_DATA_PATHS_OUT"), append(raw, '\n'), 0o644)
	}
	if err != nil {
		t.Fatal(err)
	}
}
