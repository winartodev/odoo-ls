def route(*args, **kwargs):
    def decorator(func):
        return func
    return decorator


class FakeController:

    @route('/fake/orders')
    def fake_orders(self):
        return 'fake'
