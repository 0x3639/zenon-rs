package rpc

// VecWSOriginAllowed reports whether a server with these WSOrigins upgrades a request with origin.
func VecWSOriginAllowed(rules []string, origin string) bool {
	return NewWSServer(Config{WSOrigins: rules}, nil, nil).isAllowedOrigin(origin)
}
