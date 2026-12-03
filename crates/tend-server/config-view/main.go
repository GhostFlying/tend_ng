// Command tend-router-view serves a writable directory on an already-mounted
// FUSE descriptor. Only the named configuration mountpoints are virtual.
// The namespace setup subsequently bind-mounts the accepted files onto them.
package main

import (
	"context"
	"fmt"
	"os"
	"syscall"

	"github.com/hanwen/go-fuse/v2/fs"
	"github.com/hanwen/go-fuse/v2/fuse"
)

type directory struct {
	fs.LoopbackNode
	names []string
	pins  map[string]*fs.Inode
}

func (d *directory) OnAdd(ctx context.Context) {
	for _, name := range d.names {
		file := &fs.MemRegularFile{Attr: fuse.Attr{Mode: syscall.S_IFREG | 0400}}
		d.pins[name] = d.NewPersistentInode(ctx, file, fs.StableAttr{Mode: syscall.S_IFREG})
	}
}

func (d *directory) Lookup(ctx context.Context, name string, out *fuse.EntryOut) (*fs.Inode, syscall.Errno) {
	if pin := d.pins[name]; pin != nil {
		out.Mode = syscall.S_IFREG | 0400
		return pin, 0
	}
	return d.LoopbackNode.Lookup(ctx, name, out)
}

func (d *directory) OpendirHandle(ctx context.Context, flags uint32) (fs.FileHandle, uint32, syscall.Errno) {
	stream, errno := d.LoopbackNode.Readdir(ctx)
	if errno != 0 {
		return nil, 0, errno
	}
	defer stream.Close()
	var entries []fuse.DirEntry
	for stream.HasNext() {
		entry, errno := stream.Next()
		if errno != 0 {
			return nil, 0, errno
		}
		if d.pins[entry.Name] == nil {
			entries = append(entries, entry)
		}
	}
	for _, name := range d.names {
		entries = append(entries, fuse.DirEntry{Name: name, Mode: syscall.S_IFREG})
	}
	return fs.NewListDirStream(entries), 0, 0
}

// The merged listing is in memory, but directory durability belongs to the
// backing store. SQLite can sync this directory when creating a journal.
func (d *directory) Fsync(ctx context.Context, handle fs.FileHandle, flags uint32) syscall.Errno {
	dir, err := os.Open(d.RootData.Path)
	if err != nil {
		return fs.ToErrno(err)
	}
	defer dir.Close()
	return fs.ToErrno(dir.Sync())
}

func serve(args []string) error {
	if len(args) != 2 {
		return fmt.Errorf("expected backing directory and private mountpoint list")
	}
	var stat syscall.Stat_t
	if err := syscall.Stat(args[0], &stat); err != nil {
		return err
	}
	entries, err := os.ReadDir(args[1])
	if err != nil {
		return err
	}
	data := &fs.LoopbackRoot{Path: args[0], Dev: uint64(stat.Dev)}
	root := &directory{LoopbackNode: fs.LoopbackNode{RootData: data}, pins: make(map[string]*fs.Inode)}
	data.RootNode = root
	for _, entry := range entries {
		root.names = append(root.names, entry.Name())
	}
	options := &fs.Options{MountOptions: fuse.MountOptions{EnableLocks: true}}
	server, err := fuse.NewServer(fs.NewNodeFS(root, options), "/dev/fd/3", &options.MountOptions)
	if err != nil {
		return err
	}
	server.Serve()
	return nil
}

func main() {
	if err := serve(os.Args[1:]); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
