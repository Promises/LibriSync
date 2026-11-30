import { useState, type FormEvent } from 'react';
import { useNavigate } from 'react-router';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { BookAudio, Check, Library, ListPlus, Plus, Search } from 'lucide-react';
import { librivoxApi } from '../../api/endpoints';
import { keys } from '../../api/queries';
import type { LibrivoxAddResult, LibrivoxBook, LibrivoxRefResult } from '../../api/types';
import { Badge } from '../../components/Badge';
import { Button } from '../../components/Button';
import { Card } from '../../components/Card';
import { EmptyState, ErrorState, SkeletonRows } from '../../components/Feedback';
import { Checkbox, FormField, Textarea, TextInput } from '../../components/Form';
import { PageHeader } from '../../components/Navigation';
import { toast } from '../../components/Toast';
import { formatLength, joinNames, pluralize } from '../../lib/format';
import styles from './LibrivoxPage.module.css';

const searchKey = (q: string) => ['librivox', 'search', q] as const;

/** One id or link per line; blank lines and duplicates dropped. */
function refsFrom(text: string): string[] {
  const seen = new Set<string>();
  return text
    .split('\n')
    .map((l) => l.trim())
    .filter((l) => l && !seen.has(l) && seen.add(l));
}

/** `url` if it is an absolute http(s) URL, else null: links from LibriVox's data are
 *  third-party, and a `javascript:` one would run in our origin when clicked. */
function httpUrl(url: string | null): string | null {
  if (!url) return null;
  try {
    const { protocol } = new URL(url);
    return protocol === 'http:' || protocol === 'https:' ? url : null;
  } catch {
    return null;
  }
}

function ExternalCover({ url, title }: { url: string | null; title: string }) {
  const [failed, setFailed] = useState(false);
  if (!url || failed) {
    return (
      <div className={`${styles.cover} ${styles.coverPlaceholder}`} aria-hidden>
        <BookAudio size={20} />
      </div>
    );
  }
  return (
    <img
      className={styles.cover}
      src={url}
      alt=""
      title={title}
      loading="lazy"
      decoding="async"
      referrerPolicy="no-referrer"
      onError={() => setFailed(true)}
    />
  );
}

function SearchResult({
  book,
  adding,
  onAdd,
}: {
  book: LibrivoxBook;
  adding: boolean;
  onAdd: (book: LibrivoxBook) => void;
}) {
  const link = httpUrl(book.librivoxUrl);
  return (
    <li className={styles.result}>
      <ExternalCover url={book.coverUrl} title={book.title} />
      <div className={styles.resultText}>
        <p className={styles.resultTitle}>
          {link ? (
            <a href={link} target="_blank" rel="noreferrer">
              {book.title}
            </a>
          ) : (
            book.title
          )}
        </p>
        <p className={styles.resultMeta}>{joinNames(book.authors)}</p>
        <p className={styles.resultMeta}>
          {book.readers.length > 0 && <>Read by {joinNames(book.readers, 2)} · </>}
          {formatLength(book.lengthMinutes)} · {pluralize(book.sections, 'section')}
          {book.language && book.language !== 'English' ? ` · ${book.language}` : ''}
        </p>
      </div>
      <div className={styles.resultAction}>
        {book.inLibrary ? (
          <Badge tone="success" icon={<Check size={12} aria-hidden />}>
            In library
          </Badge>
        ) : book.sections === 0 ? (
          <Badge tone="neutral" title="LibriVox has no audio files for this book yet">
            Not recorded yet
          </Badge>
        ) : (
          <Button
            size="sm"
            icon={<Plus size={14} />}
            loading={adding}
            onClick={() => onAdd(book)}
            aria-label={`Add ${book.title}`}
          >
            Add
          </Button>
        )}
      </div>
    </li>
  );
}

const STATUS_BADGE: Record<LibrivoxRefResult['status'], { tone: 'success' | 'info' | 'danger'; label: string }> = {
  added: { tone: 'success', label: 'Added' },
  alreadyInLibrary: { tone: 'info', label: 'Already in library' },
  failed: { tone: 'danger', label: 'Failed' },
};

function LineResults({ results }: { results: LibrivoxRefResult[] }) {
  return (
    <ul className={styles.lineResults} aria-label="Results per line">
      {results.map((r, i) => {
        const badge = STATUS_BADGE[r.status];
        return (
          <li key={`${i}-${r.ref}`} className={styles.lineResult}>
            <Badge tone={badge.tone}>{badge.label}</Badge>
            <div className={styles.lineText}>
              <span className={styles.lineRef}>{r.ref}</span>
              {r.title && <span className={styles.lineTitle}>{r.title}</span>}
              {r.message && <span className={styles.lineMessage}>{r.message}</span>}
              {r.queued && <span className={styles.lineTitle}>Queued for download</span>}
            </div>
          </li>
        );
      })}
    </ul>
  );
}

export function LibrivoxPage() {
  const client = useQueryClient();
  const navigate = useNavigate();
  const [download, setDownload] = useState(false);
  const [queryInput, setQueryInput] = useState('');
  const [query, setQuery] = useState('');
  const [pasted, setPasted] = useState('');
  const [lineResults, setLineResults] = useState<LibrivoxRefResult[] | null>(null);
  const [addingId, setAddingId] = useState<string | null>(null);

  const search = useQuery({
    queryKey: searchKey(query),
    queryFn: () => librivoxApi.search(query, 25),
    enabled: query.length > 0,
    staleTime: 60_000,
  });

  /** After adding: library, accounts and queue changed, and search results may now be "In library". */
  const refresh = (result: LibrivoxAddResult) => {
    const onShelf = new Set(result.results.filter((r) => r.status !== 'failed').map((r) => r.bookId));
    client.setQueriesData<LibrivoxBook[]>({ queryKey: ['librivox', 'search'] }, (list) =>
      list?.map((b) => (onShelf.has(b.bookId) ? { ...b, inLibrary: true } : b)),
    );
    void client.invalidateQueries({ queryKey: keys.books });
    void client.invalidateQueries({ queryKey: keys.accounts });
    void client.invalidateQueries({ queryKey: keys.wanted });
    if (result.results.some((r) => r.queued)) void client.invalidateQueries({ queryKey: keys.queue });
  };

  const addOne = useMutation({
    mutationFn: (book: LibrivoxBook) => librivoxApi.add([book.id], download),
    meta: { errorTitle: 'Could not add the book' },
    onMutate: (book) => setAddingId(book.id),
    onSettled: () => setAddingId(null),
    onSuccess: (result, book) => {
      refresh(result);
      const failure = result.failed[0];
      if (failure) toast.error(`Could not add ${book.title}`, failure.message);
      else toast.success('Added to the library', download ? `${book.title}: download queued.` : book.title);
    },
  });

  const addAll = useMutation({
    mutationFn: (refs: string[]) => librivoxApi.add(refs, download),
    meta: { errorTitle: 'Could not add the books' },
    onSuccess: (result) => {
      refresh(result);
      setLineResults(result.results);
      const parts = [
        `${result.added.length} added`,
        result.alreadyInLibrary.length ? `${result.alreadyInLibrary.length} already in library` : null,
        result.failed.length ? `${result.failed.length} failed` : null,
      ].filter(Boolean);
      (result.failed.length ? toast.info : toast.success)('LibriVox books', parts.join(', '));
    },
  });

  const onSearch = (e: FormEvent) => {
    e.preventDefault();
    setQuery(queryInput.trim());
  };
  const refs = refsFrom(pasted);
  const onAddAll = (e: FormEvent) => {
    e.preventDefault();
    if (refs.length) addAll.mutate(refs);
  };

  return (
    <>
      <PageHeader
        title="Add LibriVox books"
        subtitle="LibriVox audiobooks are public domain and free: volunteers read books whose copyright has expired."
        actions={
          <Button icon={<Library size={16} />} onClick={() => void navigate('/library?provider=librivox')}>
            LibriVox books in the library
          </Button>
        }
      />

      <div className={styles.options}>
        <Checkbox
          label="Download right away"
          checked={download}
          onChange={(e) => setDownload(e.target.checked)}
        />
        <p className={styles.hint}>
          Otherwise added books download in the background while the LibriVox account's “Download shelf books” is on.
          LibriVox downloads run one at a time.
        </p>
      </div>

      <div className={styles.layout}>
        <Card title="Search the catalogue" description="By title (from its start), or by an author's last name.">
          <form className={styles.searchForm} onSubmit={onSearch} role="search">
            <TextInput
              type="search"
              placeholder="e.g. Time Machine, Austen"
              aria-label="Search LibriVox"
              value={queryInput}
              onChange={(e) => setQueryInput(e.target.value)}
            />
            <Button type="submit" variant="primary" icon={<Search size={16} />} disabled={!queryInput.trim()}>
              Search
            </Button>
          </form>

          {query &&
            (search.isPending ? (
              <SkeletonRows rows={4} label="Searching LibriVox" />
            ) : search.isError ? (
              <ErrorState error={search.error} onRetry={() => void search.refetch()} />
            ) : search.data.length === 0 ? (
              <EmptyState icon={<Search size={24} />} title="Nothing found">
                LibriVox stores titles without a leading “The” or “A”; try the start of the title, or the author's
                last name.
              </EmptyState>
            ) : (
              <ul className={styles.results} aria-label="Search results">
                {search.data.map((b) => (
                  <SearchResult key={b.id} book={b} adding={addingId === b.id} onAdd={(book) => addOne.mutate(book)} />
                ))}
              </ul>
            ))}
        </Card>

        <Card
          title="Paste a list"
          description="One LibriVox id or link per line: 817, https://librivox.org/the-time-machine-by-hg-wells/ or https://archive.org/details/time_machine_0805_librivox."
        >
          <form className={styles.pasteForm} onSubmit={onAddAll}>
            <FormField label="Books" hint={refs.length ? pluralize(refs.length, 'line') : undefined}>
              {(p) => (
                <Textarea
                  {...p}
                  rows={8}
                  spellCheck={false}
                  className={styles.pasteInput}
                  value={pasted}
                  onChange={(e) => setPasted(e.target.value)}
                />
              )}
            </FormField>
            <div className={styles.pasteActions}>
              <Button
                type="submit"
                variant="primary"
                icon={<ListPlus size={16} />}
                loading={addAll.isPending}
                disabled={refs.length === 0}
              >
                Add all
              </Button>
            </div>
          </form>
          {lineResults && <LineResults results={lineResults} />}
        </Card>
      </div>
    </>
  );
}
