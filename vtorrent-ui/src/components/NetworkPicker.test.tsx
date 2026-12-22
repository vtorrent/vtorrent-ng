// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import NetworkPicker from './NetworkPicker'

afterEach(cleanup)

describe('NetworkPicker', () => {
  it('exposes the active network state to assistive technology', () => {
    const onChange = vi.fn()
    render(
      <NetworkPicker
        network="testnet"
        onChange={onChange}
        seeds=""
        onSeedsChange={vi.fn()}
      />,
    )
    expect(screen.getByTestId('network-mainnet')).toHaveAttribute('aria-pressed', 'false')
    expect(screen.getByTestId('network-testnet')).toHaveAttribute('aria-pressed', 'true')
    expect(screen.getByRole('button', { name: 'testnet' })).toHaveAttribute('aria-pressed', 'true')

    fireEvent.click(screen.getByTestId('network-mainnet'))
    expect(onChange).toHaveBeenCalledWith('mainnet')
  })
})
