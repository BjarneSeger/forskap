//go:build !linux

package standalone

func readLegacy(service, account string) (string, error) {
	return "", errImportSource
}
