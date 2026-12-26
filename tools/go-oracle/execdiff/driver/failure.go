package main

import (
	"errors"
	"fmt"
)

// nodeFailure says that a node gave no answer: its process ended or broke the protocol with this
// driver, or its store could not be read. That is no verdict on a block or momentum. It ends the run
// as a harness error (exit code 2), whatever the other node says.
type nodeFailure struct {
	node string
	err  error
}

func (f *nodeFailure) Error() string { return fmt.Sprintf("the %s node failed: %v", f.node, f.err) }
func (f *nodeFailure) Unwrap() error { return f.err }

// failureOf returns the first of errs that is a failure and not a refusal, or nil.
func failureOf(errs ...error) error {
	for _, err := range errs {
		var f *nodeFailure
		if errors.As(err, &f) {
			return f
		}
	}
	return nil
}
