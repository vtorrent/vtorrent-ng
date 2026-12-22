// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import SelectField from './SelectField'

const options = [
  { value: 'a', label: 'Alpha' },
  { value: 'b', label: 'Beta' },
  { value: 'c', label: 'Gamma' },
]

afterEach(cleanup)

function renderChoice(onChange = vi.fn(), value = 'a', disabled = false) {
  render(
    <>
      <label htmlFor="choice">Choice</label>
      <SelectField
        id="choice"
        value={value}
        options={options}
        onChange={onChange}
        disabled={disabled}
      />
    </>,
  )
  return { onChange, combo: screen.getByRole('combobox', { name: 'Choice' }) }
}

describe('SelectField', () => {
  it('opens a listbox and selects with a pointer', () => {
    const { combo, onChange } = renderChoice()
    expect(combo).toHaveAttribute('aria-expanded', 'false')
    expect(combo).toHaveTextContent('Alpha')

    fireEvent.click(combo)
    expect(combo).toHaveAttribute('aria-expanded', 'true')
    expect(screen.getByRole('listbox', { name: 'Choice' })).toBeInTheDocument()
    expect(screen.getByRole('option', { name: 'Alpha' })).toHaveAttribute('aria-selected', 'true')
    fireEvent.click(screen.getByRole('option', { name: 'Gamma' }))
    expect(onChange).toHaveBeenCalledWith('c')
    expect(combo).toHaveAttribute('aria-expanded', 'false')
  })

  it('supports arrow navigation, Enter selection and Escape dismissal', () => {
    const { combo, onChange } = renderChoice()
    combo.focus()
    fireEvent.keyDown(combo, { key: 'ArrowDown' })
    expect(combo).toHaveAttribute('aria-expanded', 'true')
    fireEvent.keyDown(combo, { key: 'ArrowDown' })
    fireEvent.keyDown(combo, { key: 'Enter' })
    expect(onChange).toHaveBeenCalledWith('b')
    expect(combo).toHaveAttribute('aria-expanded', 'false')

    fireEvent.click(combo)
    fireEvent.keyDown(combo, { key: 'Escape' })
    expect(combo).toHaveAttribute('aria-expanded', 'false')
  })

  it('closes when clicking outside and stays closed while disabled', () => {
    const { combo } = renderChoice(vi.fn(), 'a')
    fireEvent.click(combo)
    fireEvent.pointerDown(document.body)
    expect(combo).toHaveAttribute('aria-expanded', 'false')

    cleanup()
    const disabled = renderChoice(vi.fn(), 'a', true)
    expect(disabled.combo).toBeDisabled()
    fireEvent.click(disabled.combo)
    expect(disabled.combo).toHaveAttribute('aria-expanded', 'false')
  })
})
