package standalone

import ss "github.com/zalando/go-keyring/secret_service"

// keyring.Get unlocks the collection and selects the first match.
func readLegacy(service, account string) (string, error) {
	svc, err := ss.NewSecretService()
	if err != nil {
		return "", errImportSource
	}
	const busName = "org.freedesktop.secrets"
	collection := svc.Object(busName, "/org/freedesktop/secrets/aliases/default")
	locked, err := collection.GetProperty("org.freedesktop.Secret.Collection.Locked")
	if err != nil || locked.Value() != false {
		return "", errImportSource
	}
	items, err := svc.SearchItems(collection, map[string]string{"service": service, "username": account})
	if err != nil || len(items) != 1 {
		return "", errImportSource
	}
	locked, err = svc.Object(busName, items[0]).GetProperty("org.freedesktop.Secret.Item.Locked")
	if err != nil || locked.Value() != false {
		return "", errImportSource
	}
	session, err := svc.OpenSession()
	if err != nil {
		return "", errImportSource
	}
	defer func() { _ = svc.Close(session) }()
	secret, err := svc.GetSecret(items[0], session.Path())
	if err != nil {
		return "", errImportSource
	}
	return string(secret.Value), nil
}
