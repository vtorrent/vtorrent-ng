import { useCallback, useEffect, useId, useRef, useState, type KeyboardEvent } from 'react'
import { Check, ChevronDown } from 'lucide-react'
import clsx from 'clsx'

export interface SelectOption {
  value: string
  label: string
}

interface SelectFieldProps {
  value: string
  options: SelectOption[]
  onChange: (value: string) => void
  id?: string
  className?: string
  disabled?: boolean
  placeholder?: string
  required?: boolean
  'aria-label': string
  'data-testid'?: string
}

/// Accessible custom select. Native GTK dropdowns paint their own selection
/// colour, which measured 3.65:1 on the target system; this listbox uses the
/// application palette and supports pointer + keyboard selection.
export default function SelectField({
  value,
  options,
  onChange,
  id,
  className,
  disabled = false,
  placeholder,
  required = false,
  'aria-label': ariaLabel,
  'data-testid': testId,
}: SelectFieldProps) {
  const generatedId = useId()
  const controlId = id ?? `select-${generatedId.replace(/:/g, '')}`
  const listboxId = `${controlId}-listbox`
  const rootRef = useRef<HTMLDivElement>(null)
  const buttonRef = useRef<HTMLButtonElement>(null)
  const [open, setOpen] = useState(false)
  const [placement, setPlacement] = useState<'bottom' | 'top'>('bottom')
  const selectedIndex = Math.max(0, options.findIndex(option => option.value === value))
  const [rawActiveIndex, setActiveIndex] = useState(selectedIndex)
  const activeIndex = Math.min(rawActiveIndex, Math.max(0, options.length - 1))
  const selected = options.find(option => option.value === value)
  const isOpen = open && !disabled && options.length > 0
  const typeahead = useRef({ query: '', at: 0 })
  const updatePlacement = useCallback(() => {
    const rect = buttonRef.current?.getBoundingClientRect()
    if (!rect) return
    const below = window.innerHeight - rect.bottom
    const above = rect.top
    const needed = Math.min(240, options.length * 40 + 8)
    setPlacement(below < needed && above > below ? 'top' : 'bottom')
  }, [options.length])

  if ((disabled || options.length === 0) && open) setOpen(false)

  useEffect(() => {
    if (!isOpen) return
    const closeOutside = (event: PointerEvent) => {
      if (rootRef.current && !rootRef.current.contains(event.target as Node)) {
        setOpen(false)
      }
    }
    document.addEventListener('pointerdown', closeOutside)
    return () => document.removeEventListener('pointerdown', closeOutside)
  }, [isOpen])

  useEffect(() => {
    if (!isOpen) return
    const element = document.getElementById(`${listboxId}-option-${activeIndex}`)
    if (element && typeof element.scrollIntoView === 'function') {
      element.scrollIntoView({ block: 'nearest' })
    }
  }, [isOpen, activeIndex, listboxId])

  useEffect(() => {
    if (!isOpen) return
    const reposition = () => updatePlacement()
    window.addEventListener('resize', reposition)
    window.addEventListener('scroll', reposition, true)
    return () => {
      window.removeEventListener('resize', reposition)
      window.removeEventListener('scroll', reposition, true)
    }
  }, [isOpen, updatePlacement])

  const openList = () => {
    if (options.length === 0) return
    setActiveIndex(selectedIndex)
    updatePlacement()
    setOpen(true)
  }

  const choose = (option: SelectOption) => {
    setOpen(false)
    if (option.value !== value) onChange(option.value)
    buttonRef.current?.focus()
  }

  const handleKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (disabled || options.length === 0) return
    const last = options.length - 1
    switch (event.key) {
      case 'ArrowDown':
        event.preventDefault()
        if (!isOpen) openList()
        else setActiveIndex(index => Math.min(last, index + 1))
        break
      case 'ArrowUp':
        event.preventDefault()
        if (!isOpen) openList()
        else setActiveIndex(index => Math.max(0, index - 1))
        break
      case 'Home':
        if (isOpen) {
          event.preventDefault()
          setActiveIndex(0)
        }
        break
      case 'End':
        if (isOpen) {
          event.preventDefault()
          setActiveIndex(last)
        }
        break
      case 'Enter':
      case ' ':
        if (isOpen) {
          event.preventDefault()
          const option = options[activeIndex]
          if (option) choose(option)
        }
        break
      case 'Escape':
        if (isOpen) {
          event.preventDefault()
          event.stopPropagation()
          setOpen(false)
        }
        break
      case 'Tab':
        if (isOpen) setOpen(false)
        break
      default:
        if (
          event.key.length === 1 &&
          event.key !== ' ' &&
          !event.ctrlKey &&
          !event.metaKey &&
          !event.altKey
        ) {
          event.preventDefault()
          const now = Date.now()
          const query = (now - typeahead.current.at < 500 ? typeahead.current.query : '')
            + event.key.toLowerCase()
          typeahead.current = { query, at: now }
          const start = isOpen ? (activeIndex + 1) % options.length : selectedIndex
          const match = options.findIndex((option, offset) => {
            const index = (start + offset) % options.length
            return options[index].label.toLowerCase().startsWith(query)
          })
          if (match >= 0) {
            const index = (start + match) % options.length
            setActiveIndex(index)
            if (!isOpen) {
              updatePlacement()
              setOpen(true)
            }
          }
        }
        break
    }
  }

  return (
    <div ref={rootRef} className="relative w-full">
      <button
        ref={buttonRef}
        id={controlId}
        type="button"
        role="combobox"
        data-testid={testId}
        aria-label={ariaLabel}
        aria-haspopup="listbox"
        aria-expanded={isOpen}
        aria-controls={isOpen ? listboxId : undefined}
        aria-activedescendant={isOpen ? `${listboxId}-option-${activeIndex}` : undefined}
        aria-required={required || undefined}
        disabled={disabled}
        onClick={() => {
          if (disabled) return
          if (isOpen) setOpen(false)
          else openList()
        }}
        onKeyDown={handleKeyDown}
        className={clsx(
          'flex w-full items-center justify-between gap-2 text-left disabled:cursor-not-allowed disabled:opacity-50',
          className ?? 'input-field',
        )}
      >
        <span className="min-w-0 flex-1 truncate">{selected?.label ?? placeholder ?? ''}</span>
        <ChevronDown
          size={14}
          aria-hidden="true"
          className={clsx(
            'flex-shrink-0 text-gray-400 transition-transform duration-150',
            isOpen && 'rotate-180',
          )}
        />
      </button>
      {isOpen && (
        <ul
          id={listboxId}
          role="listbox"
          aria-label={ariaLabel}
          data-placement={placement}
          className={clsx(
            'absolute left-0 right-0 z-50 max-h-60 overflow-y-auto rounded-lg border border-vtorrent-900/60 bg-navy-900 py-1 text-sm shadow-xl',
            placement === 'top' ? 'bottom-full mb-1' : 'top-full mt-1',
          )}
        >
          {options.map((option, index) => (
            <li
              key={option.value}
              id={`${listboxId}-option-${index}`}
              role="option"
              aria-selected={option.value === value}
              data-active={index === activeIndex ? 'true' : undefined}
              className={clsx(
                'flex cursor-pointer items-center justify-between gap-2 px-3 py-2',
                index === activeIndex
                  ? 'bg-vtorrent-400 font-medium text-navy-950'
                  : option.value === value
                    ? 'bg-vtorrent-500/15 text-vtorrent-300'
                    : 'text-gray-200 hover:bg-navy-800',
              )}
              onMouseDown={event => event.preventDefault()}
              onClick={() => choose(option)}
            >
              <span className="min-w-0 flex-1 break-words">{option.label}</span>
              {option.value === value && <Check size={13} className="flex-shrink-0" />}
            </li>
          ))}
        </ul>
      )}
    </div>
  )
}
