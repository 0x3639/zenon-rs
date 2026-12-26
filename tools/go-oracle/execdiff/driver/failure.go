package main

import (
	"errors"
	"fmt"
	"runtime/debug"
	"time"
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

// watchdog ends the driver when nothing has happened for limit, with exit code 2 and the stacks of all
// goroutines. It is for the Go node, which runs in this process; RustNode.do has its own limit.
type watchdog struct {
	limit time.Duration
	timer *time.Timer
}

func newWatchdog(limit time.Duration) *watchdog {
	debug.SetTraceback("all")
	return &watchdog{limit, time.AfterFunc(limit, func() {
		stopRustNode()
		panic(fmt.Sprintf("HARNESS ERROR: nothing happened for %s; the stacks show where the go node or the driver hangs", limit))
	})}
}

// progress starts the limit again.
func (w *watchdog) progress() { w.timer.Reset(w.limit) }
